//! 原生蜂群看板。只保留当前会话的投影；关窗不提交，回放与翻页不改变成员游标。

mod input;
mod recovery;
mod render;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::KeyCode;
use moc_i18n::t;
use moc_protocol::methods::*;
use ratatui::layout::Rect;

use crate::app::App;
use crate::modal::Modal;
use crate::protocol::{AppEvent, EmbeddedConnection};
use crate::render::image::{ImageKey, ImageSourceSpec};

pub(super) use input::{key, mouse, picked};
pub(crate) use render::draw;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    #[default]
    Overview,
    Messages,
    Members,
    Graph,
    Raw,
    Usage,
}

const TABS: [Tab; 6] = [
    Tab::Overview,
    Tab::Messages,
    Tab::Members,
    Tab::Graph,
    Tab::Raw,
    Tab::Usage,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    Filter,
    Jump,
    Revise,
    ConfirmKill,
    ConfirmCancel,
}

#[derive(Default)]
pub(crate) struct Board {
    session: String,
    /// 附着先于 Loaded 到达，独立记住将要切入的会话。
    attached: Option<(String, Option<SwarmSummary>)>,
    summary: Option<SwarmSummary>,
    pub(crate) badge_area: Rect,
    batch: Option<recovery::Batch>,
    can_manage: bool,
    blink: bool,
    view: Option<SwarmBoard>,
    read_only: bool,
    flight: bool,
    dirty: bool,
    request: u64,
    error: Option<String>,
    tab: Tab,
    members_index: usize,
    picker: Option<(String, Option<SwarmKind>, u64)>,
    show_killed: bool,
    posts: Vec<SwarmMessage>,
    // 只在图谱页建立按序号排序的倒排表；回放每帧只需对每条边做一次二分。
    activity: std::collections::BTreeMap<String, Vec<u64>>,
    edges: std::collections::BTreeMap<(String, String, bool), Vec<u64>>,
    older: bool,
    filter: String,
    expanded: BTreeSet<u64>,
    expanded_members: BTreeSet<String>,
    goal_expanded: bool,
    follow: bool,
    selected: usize,
    scroll: usize,
    max_scroll: usize,
    edit: Option<Edit>,
    text: String,
    raw: String,
    hits: Vec<(Rect, KeyCode)>,
    rows: Vec<(Rect, usize)>,
    slider: Rect,
    preview: Option<ImageKey>,
    step: Option<usize>,
    pub(super) playing: bool,
    due: Option<Instant>,
    speed: u8,
    realtime: bool,
    broadcast: bool,
    hide_idle: bool,
    hive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    View,
    Recent,
    Earlier,
    Full,
    Jump(u64),
    Preview(u64),
    Gif,
    Off,
    Batch,
}

pub enum Reply {
    Created {
        session: String,
        display: String,
        input: Vec<InputPart>,
    },
    Data {
        session: String,
        request: u64,
        fetch: Fetch,
        result: anyhow::Result<(SwarmViewResult, Option<SwarmMessagesResult>)>,
    },
}

impl Board {
    fn reset(&mut self, session: String) {
        *self = Self {
            session,
            request: self.request.wrapping_add(1),
            follow: true,
            hive: true,
            speed: 1,
            ..Self::default()
        };
    }

    fn members(&self) -> impl Iterator<Item = &SwarmMember> {
        self.view
            .iter()
            .flat_map(|v| v.members.iter())
            .filter(|m| self.show_killed || m.status != SwarmStatus::Killed)
    }

    fn member(&self) -> Option<&SwarmMember> {
        self.members().nth(self.members_index)
    }

    pub(crate) fn summary(&self) -> Option<&SwarmSummary> {
        self.summary.as_ref()
    }

    pub(crate) fn active_summary(&self) -> Option<&SwarmSummary> {
        self.summary.as_ref().filter(|s| s.phase != SwarmPhase::Off)
    }

    #[cfg(test)]
    pub(crate) fn set_summary(&mut self, summary: Option<SwarmSummary>) {
        self.summary = summary;
    }

    pub(super) fn live(&self) -> bool {
        self.tab == Tab::Overview
            && self.preview.is_none()
            && self
                .active_summary()
                .is_some_and(|summary| summary.pulse.working > 0)
    }

    fn replay(&self) -> SwarmReplay {
        SwarmReplay {
            speed: self.speed.max(1),
            realtime: self.realtime,
            broadcast: self.broadcast,
            hide_idle: self.hide_idle,
            hive: self.hive,
        }
    }

    pub(super) fn tick(&mut self) -> bool {
        let now = Instant::now();
        if self.live() {
            if self.due.is_some_and(|t| t > now) {
                return false;
            }
            self.due = Some(now + Duration::from_millis(650));
            self.blink = !self.blink;
            return true;
        }
        if !self.playing || self.due.is_some_and(|t| t > now) {
            return false;
        }
        let i = self.step.unwrap_or(0);
        if i + 1 >= self.posts.len() {
            self.playing = false;
            self.step = None;
        } else {
            let gap = self.posts[i + 1].at_ms.saturating_sub(self.posts[i].at_ms);
            let ms = if self.realtime {
                gap.clamp(100, 5000)
            } else {
                700
            };
            self.due = Some(now + Duration::from_millis(ms / u64::from(self.speed.max(1))));
            self.step = Some(i + 1);
        }
        true
    }

    fn request(&self) -> SwarmMessagesParams {
        let mut q = SwarmMessagesParams {
            session_id: self.session.clone(),
            ..Default::default()
        };
        if self.tab == Tab::Messages {
            let mut words = Vec::new();
            for word in self.filter.split_whitespace() {
                if let Some(c) = word.strip_prefix('#') {
                    q.channel = Some(c.to_lowercase());
                } else if let Some(c) = word.strip_prefix('@') {
                    q.recipient = Some(c.to_lowercase());
                } else if let Some(c) = word.strip_prefix("from:") {
                    q.author = Some(c.to_lowercase());
                } else {
                    words.push(word);
                }
            }
            if !words.is_empty() {
                q.search = Some(words.join(" "));
            }
        }
        q
    }

    pub(super) fn paste(&mut self, text: &str) {
        if self.edit.is_some() {
            self.text.push_str(&text.replace(['\n', '\r'], " "));
        }
    }

    fn index_edges(&mut self) {
        self.edges.clear();
        self.activity.clear();
        for post in self.posts.iter().filter(|m| !m.control) {
            self.activity
                .entry(post.author.clone())
                .or_default()
                .push(post.seq);
            for name in &post.recipients {
                self.edges
                    .entry((post.author.clone(), name.clone(), post.broadcast))
                    .or_default()
                    .push(post.seq);
            }
        }
    }

    fn raw(&self) -> String {
        serde_json::to_string_pretty(&serde_json::json!({"board":self.view,"messages":self.posts}))
            .expect("蜂群投影可序列化")
    }
}

/// 校验启动新蜂群任务的前置与互斥条件；返回拒绝提示（`None` 表示允许启动）。
fn validate_start(app: &App) -> Option<String> {
    use moc_protocol::commands::SessionConflictTag;
    if app.read_only {
        return Some(t!("tui.queue.read_only").into_owned());
    }
    if let Some(failure) = app.conflict_state().check_gate(
        &[
            SessionConflictTag::SwarmMember,
            SessionConflictTag::SwarmStale,
            SessionConflictTag::PlanActive,
            SessionConflictTag::GoalActive,
            SessionConflictTag::FusionPending,
        ],
        &[],
    ) {
        return Some(super::commands::gate_notice("swarm", failure));
    }
    if app.busy() || app.focused_agent() {
        return Some(t!("tui.swarm.idle").into_owned());
    }
    None
}

/// 判断参数是否为带多余尾参的 `/swarm off ...`（防止绕过冲突校验被误当作任务文本启动）。
fn is_off_with_extra_args(rest: &str) -> bool {
    rest.split_once(char::is_whitespace)
        .is_some_and(|(first, tail)| first.eq_ignore_ascii_case("off") && !tail.trim().is_empty())
}

pub(super) fn submit(app: &mut App, connection: &EmbeddedConnection) {
    use moc_protocol::commands::{SessionConflictTag, SessionRequirementTag};
    let text = app.prompt_text();
    let Some(args) = text.trim_start().strip_prefix("/swarm") else {
        return;
    };
    let n = text.len() - args.trim_start().len();
    let rest = args.trim();
    if is_off_with_extra_args(rest) {
        app.set_notice(t!("tui.cmd.swarm_off_usage"));
        return;
    }
    let is_off = rest.eq_ignore_ascii_case("off");
    let control = (rest.is_empty() || is_off) && !app.prompt.has_attached_images();
    if is_off && !control {
        app.set_notice(t!("tui.event.slash_no_images"));
        return;
    }
    if control {
        let gate = if is_off {
            app.conflict_state().check_gate(
                &[SessionConflictTag::SwarmMember],
                &[SessionRequirementTag::SwarmActive],
            )
        } else {
            app.conflict_state()
                .check_gate(&[], &[SessionRequirementTag::SwarmPresent])
        };
        if let Some(failure) = gate {
            app.set_notice(super::commands::gate_notice("swarm", failure));
            return;
        }
    } else {
        if let Some(reason) = validate_start(app) {
            app.set_notice(reason);
            return;
        }
        if let Some(nested) = app.commands.find_nested_command(rest) {
            app.set_notice(t!(
                "tui.cmd.nested_command_fmt",
                cmd = "swarm",
                nested = nested
            ));
            return;
        }
    }
    let (mut draft, history) = app.prompt.take_submitted_draft();
    if let Some(history) = history {
        app.record_input_history(&history);
    }
    draft.replace_range(0..n, "", false);
    let text = draft.expanded_text();
    if control {
        command(app, connection, &text);
    } else {
        start(app, connection, text, draft.build_input_parts());
    }
}

pub(super) fn command(app: &mut App, connection: &EmbeddedConnection, rest: &str) {
    use moc_protocol::commands::{SessionConflictTag, SessionRequirementTag};
    let trimmed = rest.trim();
    if is_off_with_extra_args(trimmed) {
        app.set_notice(t!("tui.cmd.swarm_off_usage"));
        return;
    }
    if trimmed.is_empty() {
        if let Some(failure) = app
            .conflict_state()
            .check_gate(&[], &[SessionRequirementTag::SwarmPresent])
        {
            app.set_notice(super::commands::gate_notice("swarm", failure));
            return;
        }
        open(app, connection, Fetch::Recent);
    } else if trimmed.eq_ignore_ascii_case("off") {
        if let Some(failure) = app.conflict_state().check_gate(
            &[SessionConflictTag::SwarmMember],
            &[SessionRequirementTag::SwarmActive],
        ) {
            app.set_notice(super::commands::gate_notice("swarm", failure));
            return;
        }
        open(app, connection, Fetch::Off);
    } else {
        start(
            app,
            connection,
            trimmed.into(),
            vec![InputPart::Text {
                text: trimmed.into(),
            }],
        );
    }
}

fn start(app: &mut App, connection: &EmbeddedConnection, display: String, input: Vec<InputPart>) {
    if let Some(reason) = validate_start(app) {
        app.set_notice(reason);
        return;
    }
    let events = app.events.clone();
    let client = connection.client.clone();
    if let Some(session) = app.session.as_ref().map(|s| s.id.clone()) {
        app.push_user(display);
        app.inflight_prompts.insert(session.clone());
        app.prompt_running = true;
        app.swarm.reset(session.clone());
        moc_shared::task::spawn(async move {
            let result = client
                .call::<SwarmStart>(SwarmStartParams {
                    session_id: session.clone(),
                    input,
                })
                .await
                .map(|_| ())
                .map_err(Into::into);
            let _ = events.send(AppEvent::PromptReturned { session, result });
        });
    } else {
        let yolo = app.preferences.yolo;
        moc_shared::task::spawn(async move {
            let result = async {
                let info = crate::protocol::new_session(
                    &client,
                    yolo,
                    SessionNewParams {
                        permission: None,
                        policy_version: None,
                        cwd: None,
                        model: None,
                        title: None,
                        engine: SessionEngine::Standard,
                        plan_active: false,
                        grill: moc_protocol::GrillIntensity::Off,
                        fast_mode: false,
                        worktree: None,
                    },
                )
                .await?;
                super::bootstrap::attach_and_notify(&client, &events, &info.id, false).await?;
                Ok::<_, moc_protocol::RpcCallError>(info)
            }
            .await;
            match result {
                Ok(info) => {
                    let session = info.id.clone();
                    let _ = events.send(AppEvent::Loaded(
                        info,
                        Vec::new(),
                        false,
                        None,
                        Vec::new(),
                        false,
                        None,
                    ));
                    let _ = events.send(AppEvent::Swarm(Box::new(Reply::Created {
                        session,
                        display,
                        input,
                    })));
                }
                Err(error) => {
                    let _ = events.send(AppEvent::Notice(error.to_string()));
                }
            }
        });
    }
}

pub(super) fn attached(
    app: &mut App,
    c: &EmbeddedConnection,
    id: &str,
    summary: Option<SwarmSummary>,
) {
    app.swarm.attached = Some((id.to_owned(), summary));
    if app.session.as_ref().is_some_and(|session| session.id == id) {
        loaded(app, c, id);
    }
}

pub(super) fn loaded(app: &mut App, c: &EmbeddedConnection, id: &str) {
    // 同一会话重新加载时，SessionAttached 可能已应用过一次快照；显式的空快照仍须清空旧群。
    let incoming = match app.swarm.attached.take() {
        Some((sid, summary)) if sid == id => summary,
        None if app.swarm.session == id => app.swarm.summary.take(),
        _ => None,
    };
    app.swarm.reset(id.into());
    if let Some(summary) = incoming {
        let pending = summary.phase == SwarmPhase::Pending;
        app.swarm.summary = Some(summary);
        if (pending && app.modal.is_none()) || matches!(app.modal, Some(Modal::Swarm)) {
            open(app, c, Fetch::Recent);
        }
    }
}

pub(super) fn activity_changed(
    app: &mut App,
    swarm_id: &str,
    member: &str,
    activity: Option<String>,
) {
    let Some(board) = app.swarm.view.as_mut() else {
        return;
    };
    if board.summary.swarm_id != swarm_id {
        return;
    }
    if let Some(m) = board.members.iter_mut().find(|m| m.name == member) {
        m.activity = activity;
    }
}

pub(super) fn changed(app: &mut App, c: &EmbeddedConnection, summary: SwarmSummary) {
    let s = &mut app.swarm;
    // 同一修订号也可能是成员工具开始或结束，打开的看板需重新取活动投影。
    if let Some(prior) = &s.summary
        && prior.swarm_id == summary.swarm_id
        && (prior.revision > summary.revision || *prior == summary)
    {
        return;
    }
    if s.summary
        .as_ref()
        .is_some_and(|prior| prior.swarm_id != summary.swarm_id)
    {
        s.reset(summary.root_id.clone());
    }
    let new_posts = s
        .summary
        .as_ref()
        .is_none_or(|prior| prior.head != summary.head);
    let started =
        s.summary.is_none() && matches!(summary.phase, SwarmPhase::Planning | SwarmPhase::Running);
    let pending = summary.phase == SwarmPhase::Pending
        && s.summary
            .as_ref()
            .is_none_or(|prev| prev.phase != summary.phase);
    s.summary = Some(summary);
    if (pending || started) && app.modal.is_none() {
        open(app, c, Fetch::Recent);
    } else if matches!(app.modal, Some(Modal::Swarm)) {
        if s.flight {
            s.dirty = true;
            return;
        }
        let kind = if matches!(s.tab, Tab::Graph | Tab::Raw) && new_posts {
            Fetch::Full
        } else if new_posts && s.follow {
            Fetch::Recent
        } else {
            Fetch::View
        };
        fetch(app, c, kind, None);
    }
}

fn open(app: &mut App, c: &EmbeddedConnection, kind: Fetch) {
    let id = app
        .session
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_default();
    if app.swarm.session != id {
        app.swarm.reset(id);
    }
    if kind != Fetch::Off {
        app.set_modal(Some(Modal::Swarm));
    }
    if !app.swarm.session.is_empty() {
        fetch(app, c, kind, None);
    }
}

fn fetch(app: &mut App, c: &EmbeddedConnection, kind: Fetch, action: Option<SwarmAction>) {
    let s = &mut app.swarm;
    if s.flight && kind != Fetch::Off {
        s.dirty = true;
        return;
    }
    let mut q = s.request();
    let session = s.session.clone();
    let control = action.and_then(|action| {
        s.view.as_ref().map(|v| SwarmControlParams {
            session_id: session.clone(),
            swarm_id: v.summary.swarm_id.clone(),
            version: v.summary.version,
            action,
        })
    });
    match kind {
        Fetch::Full => {
            q.since = Some(
                s.posts
                    .last()
                    .filter(|_| !s.older && s.filter.is_empty())
                    .map_or(0, |p| p.seq),
            );
            q.limit = Some(500);
        }
        Fetch::Earlier => q.before = s.posts.first().map(|p| p.seq),
        Fetch::Jump(seq) => {
            q = SwarmMessagesParams {
                session_id: session.clone(),
                seq: Some(seq),
                ..Default::default()
            };
        }
        Fetch::Preview(seq) => {
            q.seq = Some(seq);
            q.screenshots = true;
        }
        Fetch::Gif => q.export = Some(s.replay()),
        _ => {}
    }
    s.request = s.request.wrapping_add(1);
    let request = s.request;
    s.flight = true;
    s.error = None;
    let client = c.client.clone();
    let events = app.events.clone();
    let cwd = app
        .session
        .as_ref()
        .map(|s| s.cwd.clone())
        .unwrap_or_default();
    moc_shared::task::spawn(async move {
        let result = async {
            let mut view = if let Some(control) = control {
                client.call::<SwarmControl>(control).await?
            } else {
                client
                    .call::<SwarmView>(SwarmViewParams {
                        session_id: session.clone(),
                    })
                    .await?
            };
            let Some(b) = &view.board else {
                return Ok((view, None));
            };
            q.swarm_id.clone_from(&b.summary.swarm_id);
            if kind == Fetch::Off {
                view = client
                    .call::<SwarmControl>(SwarmControlParams {
                        session_id: session.clone(),
                        swarm_id: q.swarm_id,
                        version: b.summary.version,
                        action: SwarmAction::Off,
                    })
                    .await?;
                return Ok((view, None));
            }
            if matches!(kind, Fetch::View | Fetch::Batch) {
                return Ok((view, None));
            }
            let mut page = client.call::<SwarmMessages>(q.clone()).await?;
            if kind == Fetch::Full {
                let head = page.summary.head;
                while page.more
                    && let Some(last) = page.messages.last()
                    && last.seq < head
                {
                    q.since = Some(last.seq);
                    q.before = Some(head + 1);
                    let next = client.call::<SwarmMessages>(q.clone()).await?;
                    page.more = next.more;
                    if next.messages.is_empty() {
                        break;
                    }
                    page.messages.extend(next.messages);
                }
            }
            if let Some(gif) = page.gif.take() {
                use tokio::io::AsyncWriteExt;
                let name = format!(
                    "swarm-{}-{}.gif",
                    page.summary.swarm_id, page.summary.revision
                );
                let path = std::path::Path::new(&cwd).join(name);
                let bytes = base64::engine::general_purpose::STANDARD.decode(gif)?;
                let mut file = tokio::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                    .await?;
                file.write_all(&bytes).await?;
                file.flush().await?;
                let _ = events.send(AppEvent::Notice(path.display().to_string()));
            }
            Ok((view, Some(page)))
        }
        .await;
        let _ = events.send(AppEvent::Swarm(Box::new(Reply::Data {
            session,
            request,
            fetch: kind,
            result,
        })));
    });
}

pub(super) fn apply(app: &mut App, c: &EmbeddedConnection, reply: Reply) {
    let (session, request, kind, result) = match reply {
        Reply::Created {
            session,
            display,
            input,
        } => {
            if app.session.as_ref().is_some_and(|s| s.id == session) {
                start(app, c, display, input);
            }
            return;
        }
        Reply::Data {
            session,
            request,
            fetch,
            result,
        } => (session, request, fetch, result),
    };
    let s = &mut app.swarm;
    if s.session != session || s.request != request {
        return;
    }
    s.flight = false;
    let (view, page) = match result {
        Ok(v) => v,
        Err(e) => {
            s.dirty = false;
            s.error = Some(e.to_string());
            app.set_error_notice(e.to_string());
            return;
        }
    };
    s.read_only =
        view.read_only || app.read_only || view.board.as_ref().is_some_and(|b| b.summary.paused);
    let previous = s.view.as_ref().map(|b| b.summary.phase);
    let calls = |v: &SwarmBoard| v.members.iter().map(|m| m.steps).sum::<u64>();
    let usage_changed =
        s.tab == Tab::Usage && s.view.as_ref().map(calls) != view.board.as_ref().map(calls);
    s.can_manage = !view.read_only
        && !app.read_only
        && view.board.as_ref().is_some_and(|v| {
            !matches!(v.summary.phase, SwarmPhase::Pending | SwarmPhase::Off)
                && (v.summary.paused || v.members.iter().any(recovery::eligible))
        });
    if kind == Fetch::Batch || !s.can_manage {
        s.batch = None;
    }
    s.view = view.board;
    if let Some(v) = s.view.as_ref() {
        if s.batch
            .as_ref()
            .is_some_and(|batch| batch.version != v.summary.version)
        {
            s.batch = None;
            s.error = Some(t!("core.swarm.stale").into_owned());
        }
        if v.summary.phase == SwarmPhase::Pending && previous != Some(SwarmPhase::Pending) {
            s.tab = Tab::Members;
            s.members_index = 1;
            s.scroll = 0;
        }
        if s.summary
            .as_ref()
            .is_none_or(|summary| summary.revision <= v.summary.revision)
        {
            s.summary = Some(v.summary.clone());
        }
    }
    s.members_index = s.members_index.min(s.members().count().saturating_sub(1));
    if let Some(mut page) = page {
        match kind {
            Fetch::Earlier => {
                s.selected += page.messages.len();
                page.messages.append(&mut s.posts);
                s.posts = page.messages;
                s.older = page.more;
            }
            Fetch::Full => {
                if s.older || !s.filter.is_empty() {
                    s.posts.clear();
                }
                s.posts.extend(page.messages);
                s.older = false;
                s.filter.clear();
                if s.tab == Tab::Graph {
                    s.index_edges();
                }
            }
            Fetch::Preview(_) => {
                if let Some(data) = page.preview
                    && let Some((mime, encoded)) = data.split_once(";base64,")
                {
                    let media_type = mime.trim_start_matches("data:").to_owned().into_boxed_str();
                    let key = ImageKey::from_bytes(&media_type, encoded);
                    let data = encoded.to_owned().into_boxed_str();
                    app.images
                        .state(&key, move || ImageSourceSpec::Base64 { media_type, data });
                    s.preview = Some(key);
                }
            }
            Fetch::Gif => {}
            Fetch::Jump(_) => {
                if let Some(post) = page.messages.pop() {
                    s.posts = vec![post];
                    s.follow = false;
                    s.selected = 0;
                    s.older = s.posts[0].seq > 1;
                    s.scroll = 0;
                }
            }
            _ => {
                s.posts = page.messages;
                s.older = page.more;
                if s.follow {
                    s.selected = s.posts.len().saturating_sub(1);
                    s.scroll = 0;
                }
            }
        }
    }
    if s.tab == Tab::Raw {
        s.raw = s.raw();
    }
    if usage_changed {
        super::refresh_usage(app, c, false);
    }
    if kind == Fetch::Off {
        app.set_notice(t!("tui.swarm.ended"));
    }
    if std::mem::take(&mut app.swarm.dirty) && matches!(app.modal, Some(Modal::Swarm)) {
        let f = if matches!(app.swarm.tab, Tab::Graph | Tab::Raw) {
            Fetch::Full
        } else if app.swarm.follow {
            Fetch::Recent
        } else {
            Fetch::View
        };
        fetch(app, c, f, None);
    }
}
