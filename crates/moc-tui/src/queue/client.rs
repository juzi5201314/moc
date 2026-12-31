//! Core 队列的只读投影与写请求回执。客户端暂存的草稿永远不会自动派发。
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use moc_i18n::t;
use moc_protocol::QueueChange;
use moc_protocol::{
    ClientHandle, QueueAction, QueueCommand, QueuePause, QueuePrompt, QueueSnapshot, RpcCallError,
    SessionQueue, SessionQueueParams, SessionQueueResult,
};
use serde::{Deserialize, Serialize};

use super::{App, AppEvent, EmbeddedConnection, PromptState, QueuedPrompt};

#[derive(Default)]
pub struct View {
    pub operation: Option<String>,
    pub snapshot: QueueSnapshot,
    pub remote: HashMap<u64, String>,
    pub saving: bool,
    generation: u64,
    writing: Option<String>,
    pub(super) unknown: std::collections::HashSet<u64>,
    pub(crate) submitted_recovery: Option<PathBuf>,
    staged: HashMap<u64, PathBuf>,
}

impl View {
    pub(crate) fn mark_unknown(&mut self, id: u64) {
        self.unknown.insert(id);
    }
    pub fn status(&self) -> Option<String> {
        if self.saving {
            return Some(t!("tui.queue.saving").into_owned());
        }
        if self.snapshot.submitting.is_some() {
            return Some(t!("tui.queue.submitting").into_owned());
        }
        Some(
            match self.snapshot.paused? {
                QueuePause::Interrupted => t!("tui.queue.interrupted"),
                QueuePause::Failed => t!("tui.queue.failed"),
                QueuePause::Review => t!("tui.queue.review"),
                QueuePause::Impossible => t!("tui.queue.impossible"),
                QueuePause::InvalidInput => t!("tui.queue.invalid_input"),
                QueuePause::MissingShell => t!("tui.queue.missing"),
                QueuePause::Unverified => t!("tui.queue.unverified"),
                QueuePause::Storage => t!("tui.queue.storage"),
            }
            .into_owned(),
        )
    }
}

#[derive(Serialize, Deserialize)]
struct Marker {
    request_id: String,
    session: String,
    version: u64,
    edit: bool,
    change: QueueChange,
    revision: u64,
    prompt: Option<QueuePrompt>,
}

pub struct Reply {
    session: String,
    result: Option<SessionQueueResult>,
    write: bool,
    draft: Option<PromptState>,
    staged: Option<PathBuf>,
    settled: Option<PathBuf>,
    notice: Option<String>,
    generation: u64,
    unknown: bool,
}

impl Reply {
    fn new(session: String, write: bool, generation: u64) -> Self {
        Self {
            session,
            write,
            generation,
            unknown: false,
            result: None,
            draft: None,
            staged: None,
            settled: None,
            notice: None,
        }
    }
}

fn directory(c: &EmbeddedConnection, session: &str) -> PathBuf {
    c.host.config_home().join("tui-queue").join(format!(
        "{:032x}",
        xxhash_rust::xxh3::xxh3_128(session.as_bytes())
    ))
}

fn stage(dir: &Path, marker: &Marker) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, marker)?;
    temp.as_file().sync_all()?;
    let path = dir.join(format!("{}.json", marker.request_id));
    temp.persist_noclobber(&path)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(path)
}

async fn rpc(
    client: &ClientHandle,
    session: &str,
    command: QueueCommand,
) -> Result<SessionQueueResult, RpcCallError> {
    client
        .call::<SessionQueue>(SessionQueueParams {
            session_id: session.to_owned(),
            command,
        })
        .await
}

fn install(app: &mut App, sid: &str, queue: QueueSnapshot, previews: Vec<String>) {
    let view = app.queue_views.entry(sid.to_owned()).or_default();
    if queue.version < view.snapshot.version {
        return;
    }
    let items = app.queues.entry(sid.to_owned()).or_default();
    let mut old = std::mem::take(items);
    let mut remote = HashMap::new();
    for (i, item) in queue.items.iter().enumerate() {
        let was = old
            .iter()
            .position(|p| view.remote.get(&p.id) == Some(&item.item_id))
            .and_then(|idx| old.remove(idx));
        let id = was.as_ref().map(|p| p.id).unwrap_or_else(|| {
            app.next_queue_id += 1;
            app.next_queue_id
        });
        let text = if item.shell {
            "! Shell".to_owned()
        } else {
            previews
                .get(i)
                .cloned()
                .or_else(|| was.map(|p| p.draft.text))
                .unwrap_or_else(|| "…".into())
        };
        items.push_back(QueuedPrompt {
            id,
            mode: item.mode,
            draft: PromptState::from_text(text),
        });
        remote.insert(id, item.item_id.clone());
    }
    // 非远端项是等待用户取回的草稿；主操作结束不会消费它们。
    items.extend(old.into_iter().filter(|p| !view.remote.contains_key(&p.id)));
    view.remote = remote;
    view.snapshot = queue;
}

fn refresh(app: &App, connection: &EmbeddedConnection, sid: &str) {
    let client = connection.client.clone();
    let events = app.events.clone();
    let mut reply = Reply::new(sid.to_owned(), false, app.queue_views[sid].generation);
    moc_shared::task::spawn(async move {
        match rpc(&client, &reply.session, QueueCommand::List).await {
            Ok(result) => reply.result = Some(result),
            Err(error) => reply.notice = Some(error.to_string()),
        }
        let _ = events.send(AppEvent::Queue(Box::new(reply)));
    });
}

pub fn changed(app: &mut App, c: &EmbeddedConnection, sid: &str, queue: QueueSnapshot) {
    if app.read_only && app.session.as_ref().is_some_and(|s| s.id == sid) {
        return;
    }
    let need_list = queue.items.iter().any(|i| {
        app.queue_views
            .get(sid)
            .is_none_or(|v| !v.snapshot.items.iter().any(|old| old.item_id == i.item_id))
    });
    install(app, sid, queue, Vec::new());
    if need_list {
        refresh(app, c, sid);
    }
}

pub fn attached(
    app: &mut App,
    c: &EmbeddedConnection,
    sid: &str,
    queue: Option<QueueSnapshot>,
    operation: Option<String>,
) {
    let view = app.queue_views.entry(sid.to_owned()).or_default();
    view.operation = operation;
    view.generation += 1;
    view.snapshot = QueueSnapshot::default();
    let generation = view.generation;
    let writing = view.writing.clone();
    let Some(queue) = queue else {
        install(app, sid, QueueSnapshot::default(), Vec::new());
        return;
    };
    install(app, sid, queue, Vec::new());
    if !app.queue_views[sid].snapshot.items.is_empty() {
        refresh(app, c, sid);
    }
    let dir = directory(c, sid);
    let events = app.events.clone();
    let client = c.client.clone();
    let session = sid.to_owned();
    moc_shared::task::spawn(async move {
        let Ok(mut files) = tokio::fs::read_dir(&dir).await else {
            return;
        };
        while let Ok(Some(file)) = files.next_entry().await {
            let path = file.path();
            if !path
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "draft")
            {
                continue;
            }
            let Ok(bytes) = tokio::fs::read(&path).await else {
                continue;
            };
            let Ok(marker) = serde_json::from_slice::<Marker>(&bytes) else {
                continue;
            };
            if marker.session != session || writing.as_ref() == Some(&marker.request_id) {
                continue;
            }
            let mut reply = Reply::new(session.clone(), false, generation);
            if path.extension().is_some_and(|ext| ext == "draft") {
                reply.staged = Some(path);
                reply.draft = marker.prompt.as_ref().and_then(PromptState::from_queue);
            } else {
                resolve(&client, &mut reply, marker, path, None).await;
            }
            let _ = events.send(AppEvent::Queue(Box::new(reply)));
        }
    });
}

async fn resolve(
    client: &ClientHandle,
    reply: &mut Reply,
    marker: Marker,
    path: PathBuf,
    response: Option<Result<SessionQueueResult, RpcCallError>>,
) {
    let rejected = matches!(&response, Some(Err(RpcCallError::Rpc(e))) if e.code != moc_protocol::RpcErrorCode::InternalError.code());
    let result = match response {
        Some(Ok(result)) => Some(result),
        Some(Err(error)) if rejected => {
            reply.notice = Some(error.to_string());
            None
        }
        _ => rpc(
            client,
            &marker.session,
            QueueCommand::Receipt {
                request_id: marker.request_id.clone(),
            },
        )
        .await
        .ok(),
    };
    let accepted = result
        .as_ref()
        .and_then(|r| r.receipt.as_ref())
        .is_some_and(|r| {
            // 请求在途时开始压缩，Core 会将中断转为普通排队。
            r.request_id == marker.request_id
                && (r.change == marker.change
                    || (marker.change == QueueChange::Interrupt
                        && r.change == QueueChange::Enqueue))
        });
    reply.result = result;
    if accepted || rejected {
        reply.settled = Some(path.clone());
    }
    if !accepted && !rejected {
        reply.notice = Some(t!("tui.queue.unknown").into_owned());
        reply.unknown = true;
        reply.staged = Some(path);
        reply.draft = marker.prompt.as_ref().and_then(PromptState::from_queue);
    } else if accepted == marker.edit && marker.prompt.is_some() {
        reply.draft = marker.prompt.as_ref().and_then(PromptState::from_queue);
        // 草稿与核对标记用同一目录内的重命名结算；进程退出后也能取回。
        let recovered = path.with_extension("draft");
        match tokio::fs::rename(&path, &recovered).await {
            Ok(()) => reply.staged = Some(recovered),
            Err(error) => {
                reply.notice = Some(error.to_string());
                reply.staged = Some(path);
            }
        }
    } else {
        let _ = tokio::fs::remove_file(path).await;
    }
}

pub fn apply(app: &mut App, c: &EmbeddedConnection, reply: Reply) {
    let sid = reply.session;
    let current = app.session.as_ref().is_some_and(|s| s.id == sid);
    let view = app.queue_views.entry(sid.clone()).or_default();
    if reply.write {
        view.saving = false;
        view.writing = None;
    }
    // 重连查到回执后只撤下同一请求的未确认副本。已取回编辑的草稿不在 staged 中。
    if let Some(path) = &reply.settled
        && let Some(id) = view
            .unknown
            .iter()
            .copied()
            .find(|id| view.staged.get(id) == Some(path))
    {
        view.unknown.remove(&id);
        view.staged.remove(&id);
        if let Some(items) = app.queues.get_mut(&sid) {
            items.retain(|item| item.id != id);
        }
    }
    let same_generation = view.generation == reply.generation;
    if !same_generation && !reply.write {
        return;
    }
    if same_generation && let Some(result) = reply.result {
        install(app, &sid, result.queue, result.previews);
    }
    if reply.write && (reply.notice.is_some() || !same_generation) && !(current && app.read_only) {
        refresh(app, c, &sid);
    }
    if let Some(mut draft) = reply.draft {
        let view = app.queue_views.entry(sid.clone()).or_default();
        if reply.staged.as_ref().is_some_and(|path| {
            view.staged.values().any(|old| old == path)
                || app.prompt.recovery.as_ref() == Some(path)
        }) {
            return;
        }
        if current
            && !app.read_only
            && app.prompt_stash.is_none()
            && app.prompt.is_empty()
            && !reply.unknown
        {
            draft.recovery = reply.staged;
            app.prompt.restore_draft(draft);
            crate::refs::request_inspection(app, c);
            app.set_notice(t!("tui.queue.recovered"));
        } else {
            app.next_queue_id += 1;
            let id = app.next_queue_id;
            if let Some(path) = reply.staged {
                view.staged.insert(id, path);
            }
            if reply.unknown {
                view.unknown.insert(id);
            }
            app.queues
                .entry(sid.clone())
                .or_default()
                .push_back(QueuedPrompt {
                    id,
                    mode: draft.mode,
                    draft,
                });
        }
    }
    if current && let Some(notice) = reply.notice {
        app.set_error_notice(notice);
    }
}

pub fn take_copy(app: &mut App, session: &str, id: u64) -> Option<PathBuf> {
    let view = app.queue_views.get_mut(session)?;
    view.unknown.remove(&id);
    view.staged.remove(&id)
}

pub fn discard_copy(app: &mut App, session: &str, id: u64) {
    if let Some(path) = take_copy(app, session, id) {
        let _ = std::fs::remove_file(path);
    }
}

pub fn write(
    app: &mut App,
    c: &EmbeddedConnection,
    session: String,
    action: QueueAction,
    edit: bool,
) {
    submit(app, c, session, action, edit, None);
}

pub fn submit(
    app: &mut App,
    c: &EmbeddedConnection,
    session: String,
    action: QueueAction,
    edit: bool,
    previous: Option<PathBuf>,
) {
    let change = match &action {
        QueueAction::Enqueue { .. } => QueueChange::Enqueue,
        QueueAction::Interrupt { .. } => QueueChange::Interrupt,
        QueueAction::Shell { .. } => QueueChange::Shell,
        QueueAction::Remove { .. } => QueueChange::Remove,
        QueueAction::Move { .. } => QueueChange::Move,
        QueueAction::SendNow { .. } => QueueChange::SendNow,
    };
    let shell = if let QueueAction::Shell { command, .. } = &action {
        Some(PromptState::from_text(format!(
            "{}{}",
            if command.exclude_from_context {
                "!!"
            } else {
                "!"
            },
            command.command
        )))
    } else {
        None
    };
    let prompt = match &action {
        QueueAction::Enqueue { prompt, .. } | QueueAction::Interrupt { prompt, .. } => {
            Some(prompt.clone())
        }
        _ => None,
    };
    let view = app.queue_views.entry(session.clone()).or_default();
    if !c.session_queue || view.saving || app.read_only {
        let mut reply = Reply::new(session, false, view.generation);
        reply.draft = prompt.as_ref().and_then(PromptState::from_queue).or(shell);
        reply.staged = previous;
        reply.notice = Some(
            if !c.session_queue {
                t!("tui.queue.unsupported")
            } else if app.read_only {
                t!("tui.queue.read_only")
            } else {
                t!("tui.queue.saving")
            }
            .into_owned(),
        );
        apply(app, c, reply);
        return;
    }
    view.saving = true;
    let version = view.snapshot.version;
    let dir = directory(c, &session);
    let client = c.client.clone();
    let events = app.events.clone();
    app.next_queue_id += 1;
    let request_id = format!(
        "tui-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        app.next_queue_id
    );
    view.writing = Some(request_id.clone());
    let mut marker = Marker {
        session: session.clone(),
        request_id: request_id.clone(),
        version,
        change,
        revision: app.next_queue_id,
        edit,
        prompt,
    };
    let mut reply = Reply::new(session.clone(), true, view.generation);
    app.set_notice(t!("tui.queue.saving"));
    moc_shared::task::spawn(async move {
        if let QueueAction::Remove { item_id } = &action
            && edit
        {
            marker.prompt = rpc(
                &client,
                &session,
                QueueCommand::Get {
                    item_id: item_id.clone(),
                },
            )
            .await
            .ok()
            .filter(|r| r.queue.version == version)
            .and_then(|r| r.prompt);
            if marker
                .prompt
                .as_ref()
                .and_then(PromptState::from_queue)
                .is_none()
            {
                reply.notice = Some(t!("tui.queue.invalid").into_owned());
                let _ = events.send(AppEvent::Queue(Box::new(reply)));
                return;
            }
        }
        let (marker, path) = match moc_shared::task::spawn_blocking(move || {
            let path = stage(&dir, &marker);
            (marker, path)
        })
        .await
        {
            Ok(pair) => pair,
            Err(error) => {
                reply.notice = Some(error.to_string());
                let _ = events.send(AppEvent::Queue(Box::new(reply)));
                return;
            }
        };
        match path {
            Ok(path) => {
                if let Some(path) = previous {
                    let _ = tokio::fs::remove_file(path).await;
                }
                let response = rpc(
                    &client,
                    &session,
                    QueueCommand::Write {
                        request_id,
                        expected_version: version,
                        action,
                    },
                )
                .await;
                resolve(&client, &mut reply, marker, path, Some(response)).await;
                if reply.notice.is_some() && reply.draft.is_none() {
                    reply.draft = shell;
                }
            }
            Err(error) => {
                if !edit {
                    reply.draft = marker
                        .prompt
                        .as_ref()
                        .and_then(PromptState::from_queue)
                        .or(shell);
                    reply.staged = previous;
                }
                reply.notice = Some(error.to_string());
            }
        }
        let _ = events.send(AppEvent::Queue(Box::new(reply)));
    });
}
