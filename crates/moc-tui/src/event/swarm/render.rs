//! 看板与回放只使用协议投影。小终端纵排，消息正文只排版选中项附近的窗口。

use std::collections::BTreeMap;

use ratatui::{
    Frame,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::render::wrap::{truncate, wrap_spans, wrap_text};
use crate::theme::Theme;

fn tr(key: &str) -> String {
    moc_i18n::translate(format!("tui.swarm.{key}")).into_owned()
}
fn phase(p: SwarmPhase) -> String {
    tr(match p {
        SwarmPhase::Planning => "planning",
        SwarmPhase::Pending => "pending",
        SwarmPhase::Running => "running",
        SwarmPhase::Complete => "complete",
        SwarmPhase::Off => "off",
    })
}
fn status(m: &SwarmMember) -> String {
    if m.suspended {
        return tr("interrupted");
    }
    if m.queued {
        return tr("queued");
    }
    if m.reason.as_deref() == Some("waiting_for_user") || m.proposed_model.is_some() {
        return tr("user");
    }
    tr(match m.status {
        SwarmStatus::Working => "working",
        SwarmStatus::Waiting if m.done => "done",
        SwarmStatus::Waiting => "waiting",
        SwarmStatus::Stopped => "stopped",
        SwarmStatus::Killed => "killed",
    })
}

fn kind(m: &SwarmMember) -> String {
    m.kind.map_or_else(
        || tr("coordinator"),
        |k| {
            moc_i18n::translate(format!("core.config.fields.swarm_models_{}.label", k.key()))
                .into_owned()
        },
    )
}

struct Rows {
    width: usize,
    lines: Vec<Line<'static>>,
    targets: Vec<(usize, usize)>,
    anchor: Option<usize>,
}

impl Rows {
    fn line(&mut self, text: impl AsRef<str>, color: Color) {
        self.lines.extend(
            wrap_text(text.as_ref(), self.width)
                .into_iter()
                .map(|v| Line::styled(v, Style::new().fg(color))),
        );
    }
    /// 按最大行数折叠长正文（未展开且超行时末行补 `…`），返回文本是否超过折叠阈值。
    fn fold_line(&mut self, text: &str, max_lines: usize, expanded: bool, color: Color) -> bool {
        let wrapped = wrap_text(text, self.width);
        let overflow = max_lines > 0 && wrapped.len() > max_lines;
        if expanded || !overflow {
            self.lines.extend(
                wrapped
                    .into_iter()
                    .map(|v| Line::styled(v, Style::new().fg(color))),
            );
            return overflow;
        }
        for v in wrapped.iter().take(max_lines - 1) {
            self.lines
                .push(Line::styled(v.clone(), Style::new().fg(color)));
        }
        let clipped = truncate(format!("{}…", wrapped[max_lines - 1]), self.width).into_owned();
        self.lines
            .push(Line::styled(clipped, Style::new().fg(color)));
        true
    }
    fn item(&mut self, index: usize, selected: bool, text: String, theme: &Theme) {
        let style = if selected {
            Style::new()
                .fg(theme.accent_user)
                .bg(theme.bg_selection)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.text_primary)
        };
        if selected {
            self.anchor = Some(self.lines.len());
        }
        self.targets.push((self.lines.len(), index));
        self.lines
            .push(Line::styled(truncate(text, self.width).into_owned(), style));
    }
}

fn overview(s: &Board, b: &SwarmBoard, r: &mut Rows, t: &Theme) {
    let pulse = &b.summary.pulse;
    if pulse.members > 0 && b.summary.phase != SwarmPhase::Pending {
        let tokens: u64 = b.members.iter().map(|m| m.tokens).sum();
        r.line(
            format!(
                "⬢ {}   {}/{} {}   {} {}   {} {}   {tokens} tokens",
                tr("live"),
                pulse.working,
                pulse.members,
                tr("working"),
                pulse.queued,
                tr("queued"),
                pulse.interrupted,
                tr("interrupted")
            ),
            if pulse.interrupted > 0 {
                t.accent_warning
            } else {
                t.accent_running
            },
        );
        for m in b
            .members
            .iter()
            .filter(|m| m.session_id.is_some() && m.status != SwarmStatus::Killed)
        {
            let (glyph, color) = if m.suspended
                || m.proposed_model.is_some()
                || m.reason.as_deref() == Some("waiting_for_user")
            {
                ("!", t.accent_warning)
            } else if m.status == SwarmStatus::Working {
                (if s.blink { "⬢" } else { "⬡" }, t.accent_running)
            } else if m.queued {
                ("◷", t.accent_thinking)
            } else if m.done {
                ("✓", t.accent_success)
            } else {
                ("·", t.text_secondary)
            };
            let task = m.activity.as_deref().unwrap_or(&m.model);
            let text = format!(
                " {glyph} @{}  {}  {}  {}",
                m.name,
                status(m),
                crate::render::format_tokens(m.tokens),
                task
            );
            r.lines.push(Line::styled(
                truncate(text, r.width).into_owned(),
                Style::new().fg(color),
            ));
        }
        for item in &b.recent {
            let text = format!("#{}  {}", item.seq, item.text.replace(['\n', '\r'], " "));
            r.lines.push(Line::styled(
                truncate(text, r.width).into_owned(),
                Style::new().fg(t.link),
            ));
        }
    }
    if !b.goal.is_empty() && r.fold_line(&b.goal, 3, s.goal_expanded, t.text_primary) {
        r.line(format!("  [e] {}", tr("expand")), t.gray_bright);
    }
    r.line(tr("shared"), t.text_secondary);
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for m in b
        .members
        .iter()
        .filter(|m| m.kind.is_some_and(|k| !k.auxiliary()) && m.status != SwarmStatus::Killed)
    {
        groups
            .entry(&m.group)
            .or_default()
            .push(if pulse.members > 1 {
                m.name.clone()
            } else {
                format!("{} · {}", m.name, status(m))
            });
    }
    for (group, names) in groups {
        r.line(format!("◆ {group}   {}", names.join("   ")), t.accent_model);
    }
    for w in &b.warnings {
        r.line(format!("⚠ {}  {w}", tr("overlap")), t.accent_warning);
    }
    for m in b.members.iter().filter(|m| m.status != SwarmStatus::Killed) {
        if m.proposed_model.is_some() || m.reason.as_deref() == Some("waiting_for_user") {
            r.line(format!("{}  @{}", tr("user"), m.name), t.accent_warning);
        } else if let Some(reason) = &m.reason {
            r.line(format!("@{}  {reason}", m.name), t.accent_error);
        }
    }
    if !b.decisions.is_empty() {
        r.line(tr("evidence"), t.accent_assistant);
    }
    for ev in b.decisions.iter().rev() {
        r.line(format!("#{}  {}", ev.seq, ev.text), t.text_primary);
    }
    let mut shots = s
        .posts
        .iter()
        .rev()
        .filter(|p| p.screenshot.is_some())
        .peekable();
    if shots.peek().is_some() {
        r.line(tr("screenshots"), t.accent_tool);
    }
    for post in shots {
        r.line(
            format!("#{}  {}  {}", post.seq, post.author, post.text),
            t.link,
        );
    }
}

fn roster(s: &Board, b: &SwarmBoard, r: &mut Rows, t: &Theme) {
    let Some(m) = s.member() else {
        return;
    };
    let show_checks = s.can_manage && b.summary.phase != SwarmPhase::Pending;
    let start = s.members_index.saturating_sub(3);
    for (i, member) in s.members().enumerate().skip(start).take(7) {
        let selected = i == s.members_index;
        let check = if show_checks && recovery::eligible(member) {
            if s.batch
                .as_ref()
                .is_some_and(|batch| batch.selected.contains(&member.name))
            {
                "[×] "
            } else {
                "[ ] "
            }
        } else {
            ""
        };
        r.item(
            i,
            selected,
            format!(
                "{} {check}{}{} · {}  {}  {}  ({})",
                if selected { "›" } else { " " },
                member.name,
                member
                    .workspace
                    .as_ref()
                    .map_or_else(String::new, |task| format!(" [⎇ {task}]")),
                kind(member),
                status(member),
                member.model,
                tr(&member.source)
            ),
            t,
        );
    }
    r.anchor = None;
    if let Some(batch) = &s.batch {
        let interrupted = batch.targets(b).filter(|m| m.suspended).count();
        let model = batch.model.clone().unwrap_or_else(|| tr("keep_models"));
        r.line(
            format!(
                "{}: {}   {}: {interrupted}   {}: {model}",
                tr("selected"),
                batch.selected.len(),
                tr("interrupted"),
                tr("next"),
            ),
            t.accent_running,
        );
        if let Some(confirm) = batch.confirm {
            match confirm {
                recovery::Confirm::Resume => {
                    r.line(tr("recover_cost"), t.accent_warning);
                    if batch.model.is_some() && batch.targets(b).any(|m| m.kind.is_none()) {
                        r.line(tr("lead_warning"), t.accent_warning);
                    }
                    for target in batch
                        .targets(b)
                        .filter(|m| batch.model.is_some() || m.suspended)
                    {
                        let next = batch
                            .model
                            .as_ref()
                            .or(target.next_model.as_ref())
                            .unwrap_or(&target.model);
                        let action = if target.suspended {
                            tr("paused_resume")
                        } else {
                            tr("next")
                        };
                        r.line(
                            format!("{action}  @{}  → {next}", target.name),
                            t.text_primary,
                        );
                    }
                }
                recovery::Confirm::Kill => {
                    r.line(tr("confirm_batch_kill"), t.accent_warning);
                    let names: Vec<_> = batch.targets(b).map(|m| format!("@{}", m.name)).collect();
                    r.line(names.join("  "), t.text_primary);
                }
            }
        }
    }
    r.line(
        format!("{} · {}  {} ({})", m.name, kind(m), m.model, tr(&m.source)),
        t.accent_model,
    );
    if let Some(next) = &m.next_model {
        r.line(format!("{}: {next}", tr("next")), t.accent_running);
    }
    if let Some(proposal) = &m.proposed_model {
        r.line(
            format!("{}: {proposal}   y/n", tr("proposal")),
            t.accent_warning,
        );
    }
    if let Some(reason) = &m.reason {
        r.line(reason, t.accent_error);
    }
    if let Some(activity) = &m.activity {
        r.line(activity, t.accent_running);
    }
    let expanded = s.expanded_members.contains(&m.name);
    if m.kind.is_some() {
        r.line(
            format!(
                "{}  ·  {} @{}  ·  {} main {}",
                m.group,
                tr("recruiter"),
                m.recruiter,
                tr("channels"),
                m.channels.join(" ")
            ),
            t.gray_bright,
        );
        let writes_line = format!(
            "{}: {}",
            tr("writes"),
            if m.writes.is_empty() {
                "—".to_owned()
            } else {
                m.writes.join(", ")
            }
        );
        r.fold_line(&writes_line, 2, expanded, t.text_secondary);
        for (key, value) in [
            ("dependencies", m.dependencies.as_str()),
            ("acceptance", m.acceptance.as_str()),
        ] {
            if value.is_empty() {
                continue;
            }
            let line = format!("{}: {value}", tr(key));
            r.fold_line(&line, 2, expanded, t.text_secondary);
        }
    }
    for w in &b.warnings {
        r.line(format!("⚠ {}  {w}", tr("overlap")), t.accent_warning);
    }
    r.line(
        format!(
            "{} {}   {} {}   {} {}   {} tokens",
            m.steps,
            tr("steps"),
            m.posts,
            tr("posts"),
            m.unread,
            tr("unread"),
            m.tokens
        ),
        t.accent_assistant,
    );
    r.line(
        format!(
            "{} #{}   {} #{} · {}",
            tr("through"),
            m.processed,
            tr("wait_cursor"),
            m.waiting_since,
            tr(if m.mentions_only {
                "mentions"
            } else {
                "visible"
            })
        ),
        t.gray_bright,
    );
    if !m.brief.is_empty() && r.fold_line(&m.brief, 3, expanded, t.text_primary) {
        r.line(format!("  [e] {}", tr("expand")), t.gray_bright);
    }
}

fn messages(s: &Board, b: &SwarmBoard, r: &mut Rows, t: &Theme, height: usize) {
    if !s.filter.is_empty() {
        r.line(format!("/ {}", s.filter), t.accent_tool);
    }
    let processed = b
        .members
        .iter()
        .find(|m| m.session_id.as_ref() == Some(&s.session))
        .map_or(0, |m| m.processed);
    // 倒序渲染（最新帖置顶），内部仍维持 s.posts 升序以复用图谱回放与二分定位。
    let oldest_unread = s
        .posts
        .iter()
        .find(|p| !p.control && p.seq > processed)
        .map(|p| p.seq);
    let pos = s.posts.len().saturating_sub(1).saturating_sub(s.selected);
    let start = pos.saturating_sub(height);
    let mut previous = None;
    for (i, post) in s
        .posts
        .iter()
        .enumerate()
        .rev()
        .skip(start)
        .take(2 * height + 1)
    {
        let group = (&post.author, &post.channel);
        let selected = i == s.selected;
        let secs = post.at_ms / 1000;
        if previous != Some(group) || selected {
            r.item(
                i,
                selected,
                format!(
                    "#{}  {}   #{}   {:02}:{:02}:{:02} UTC{}",
                    post.seq,
                    post.author,
                    post.channel,
                    secs / 3600 % 24,
                    secs / 60 % 60,
                    secs % 60,
                    if post.screenshot.is_some() {
                        "  ▧"
                    } else {
                        ""
                    }
                ),
                t,
            );
        } else {
            r.targets.push((r.lines.len(), i));
        }
        previous = Some(group);
        let mut spans = Vec::new();
        if !selected {
            spans.push(Span::styled(
                format!("#{} ", post.seq),
                Style::new().fg(t.gray),
            ));
        }
        let full = selected && s.expanded.contains(&post.seq);
        let text: std::borrow::Cow<'_, str> = if full {
            post.text.as_str().into()
        } else {
            truncate(post.text.replace(['\n', '\r'], " "), r.width * 2)
                .into_owned()
                .into()
        };
        for token in text.split_inclusive(char::is_whitespace) {
            let fg = if token.contains('@') || token.starts_with('#') {
                t.accent_user
            } else if post.control {
                t.gray
            } else {
                t.text_primary
            };
            spans.push(Span::styled(token.to_owned(), Style::new().fg(fg)));
        }
        r.lines.extend(wrap_spans(&spans, r.width));
        if oldest_unread == Some(post.seq) {
            r.line(format!("──── {} ────", tr("unread")), t.accent_warning);
            previous = None;
        }
    }
    if s.posts.is_empty() {
        r.line(tr("empty"), t.gray_bright);
    }
}

fn graph(s: &Board, b: &SwarmBoard, r: &mut Rows, t: &Theme) {
    let end = s.step.map_or(s.posts.len(), |i| (i + 1).min(s.posts.len()));
    let current = s.posts[..end].last();
    let cursor = current.map_or(0, |p| p.seq);
    r.line(
        format!(
            "{}   #{cursor}/{}   {}×   {}   {}",
            if s.hive {
                "Hive".into()
            } else {
                tr("relations")
            },
            b.summary.head,
            s.speed.max(1),
            tr(if s.realtime { "realtime" } else { "uniform" }),
            if s.step.is_none() {
                tr("latest")
            } else {
                String::new()
            }
        ),
        t.accent_assistant,
    );
    if let Some(p) = current {
        r.line(
            format!("{}: {}", p.author, truncate(&p.text[..], r.width)),
            t.text_secondary,
        );
    }
    let mut groups = BTreeMap::<_, Vec<String>>::new();
    for m in b
        .members
        .iter()
        .filter(|m| !m.kind.is_some_and(SwarmKind::auxiliary))
    {
        let n = s
            .activity
            .get(&m.name)
            .map_or(0, |v| v.partition_point(|seq| *seq <= cursor));
        if s.hide_idle && n == 0 {
            continue;
        }
        let symbol = if current.is_some_and(|p| p.author == m.name) {
            "⬢"
        } else {
            "⬡"
        };
        groups
            .entry(&m.group)
            .or_default()
            .push(format!("{symbol} {} ({n})", m.name));
    }
    if s.hive {
        for (name, items) in groups {
            r.line(
                format!(
                    "╭─ {}",
                    if name.is_empty() {
                        tr("coordinator")
                    } else {
                        name.clone()
                    }
                ),
                t.accent_model,
            );
            r.line(format!("╰─ {}", items.join(" ─ ")), t.text_primary);
        }
    } else {
        for ((from, to, all), seqs) in &s.edges {
            if *all && !s.broadcast {
                continue;
            }
            let n = seqs.partition_point(|seq| *seq <= cursor);
            if n == 0 {
                continue;
            }
            let link = "━".repeat((n.ilog2() + 1).min(8) as usize);
            r.line(
                format!("{from} {link}▶ {to}  ×{n}"),
                if seqs[n - 1] == cursor {
                    t.accent_success
                } else {
                    t.text_primary
                },
            );
        }
    }
}

fn buttons(s: &Board) -> Vec<(KeyCode, String)> {
    use KeyCode::{Char, Enter, Esc};
    let mut keys = Vec::new();
    if let Some(b) = &s.view {
        let pending = b.summary.phase == SwarmPhase::Pending;
        if s.tab == Tab::Members
            && !pending
            && let Some(batch) = &s.batch
        {
            if let Some(confirm) = batch.confirm {
                return vec![
                    (
                        Enter,
                        tr(match confirm {
                            recovery::Confirm::Resume => "confirm_resume",
                            recovery::Confirm::Kill => "confirm",
                        }),
                    ),
                    (Esc, tr("cancel")),
                ];
            }
            if batch.can_resume(b) {
                keys.push((Enter, "paused_resume"));
            }
            if batch.can_pause(b) {
                keys.push((Char('p'), "pause"));
            }
            if batch.can_stage(b) {
                keys.push((Char('s'), "stage"));
            }
            keys.push((Char('m'), "model"));
            if batch.can_kill(b) {
                keys.push((Char('x'), "kill"));
            }
            keys.extend([
                (Char(' '), "toggle"),
                (Char('a'), "all_bees"),
                (Char('f'), "failed_only"),
                (Char('='), "same_model"),
                (Char('c'), "clear"),
            ]);
            return keys.into_iter().map(|(key, id)| (key, tr(id))).collect();
        }
        if s.can_manage && (b.summary.paused || b.summary.pulse.interrupted > 0) {
            keys.push((Char('r'), "recover"));
        }
        if pending && !s.read_only {
            keys.extend([
                (Char('a'), "approve"),
                (Char('r'), "revise"),
                (Char('x'), "cancel"),
            ]);
        }
        match s.tab {
            Tab::Members => {
                if !s.read_only {
                    keys.extend([(Char('m'), "model"), (Char('b'), "batch")]);
                    if s.member().is_some_and(|m| m.proposed_model.is_some()) {
                        keys.extend([(Char('y'), "yes"), (Char('n'), "no")]);
                    }
                    if !pending {
                        keys.push((Char('x'), "kill"));
                    }
                }
                if !pending {
                    if s.can_manage {
                        keys.extend([(Char(' '), "toggle"), (Char('a'), "all_bees")]);
                    }
                    keys.extend([(Enter, "enter"), (Char('h'), "removed")]);
                }
                keys.push((Char('e'), "expand"));
            }
            Tab::Overview => {
                keys.extend([
                    (Char('e'), "expand"),
                    (Char('#'), "jump"),
                    (Char('i'), "preview"),
                ]);
            }
            Tab::Messages => keys.extend([
                (Char('/'), "filter"),
                (Char('#'), "jump"),
                (Char('p'), "prev"),
                (Char('l'), "latest"),
                (Enter, "expand"),
                (Char('i'), "preview"),
            ]),
            Tab::Graph => keys.extend([
                (Char(' '), "play"),
                (Char('g'), "graph"),
                (Char('+'), "speed"),
                (Char('l'), "latest"),
                (Char('e'), "savegif"),
                (Char('t'), "realtime"),
                (Char('b'), "broadcast"),
                (Char('h'), "idle_filter"),
            ]),
            Tab::Usage => keys.push((Char('l'), "refresh")),
            Tab::Raw => keys.push((Char('c'), "copy")),
        }
    }
    keys.push((Esc, "close"));
    keys.into_iter().map(|(key, id)| (key, tr(id))).collect()
}

fn footer(frame: &mut Frame, area: Rect, s: &mut Board, t: &Theme) {
    if let Some(mode) = s.edit {
        let prompt = tr(match mode {
            Edit::Revise => "revise",
            Edit::Filter => "filter_hint",
            Edit::Jump => "jump",
            Edit::ConfirmKill => "confirm_kill",
            Edit::ConfirmCancel => "confirm_cancel",
        });
        frame.render_widget(
            Paragraph::new(format!(
                "{prompt}  {}▏\n↵ {}   Esc {}",
                s.text,
                tr("confirm"),
                tr("cancel")
            ))
            .style(Style::new().fg(t.accent_warning)),
            area,
        );
        return;
    }
    let mut x = area.x;
    let mut y = area.y;
    for (code, label) in buttons(s) {
        let key = match code {
            KeyCode::Char(' ') => "␣".into(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "↵".into(),
            _ => "Esc".into(),
        };
        let item = format!(" {key} {label} ");
        let width = item.width() as u16;
        if x + width > area.right() {
            x = area.x;
            y += 1;
        }
        if y >= area.bottom() {
            break;
        }
        let rect = Rect::new(x, y, width.min(area.width), 1);
        let fg = if code == KeyCode::Char('a') {
            t.accent_success
        } else {
            t.accent_user
        };
        frame.render_widget(
            Paragraph::new(item).style(Style::new().fg(fg).bg(t.bg_highlight)),
            rect,
        );
        s.hits.push((rect, code));
        x += width + 1;
    }
}

pub(crate) fn draw(frame: &mut Frame, app: &mut App) {
    let t = app.theme;
    let s = &mut app.swarm;
    let area = frame.area();
    app.image_slots.clear();
    app.modal_card_area = area;
    app.modal_drawn = true;
    s.hits.clear();
    s.rows.clear();
    s.slider = Rect::default();
    let title = s.view.as_ref().map_or_else(
        || tr("settings_title"),
        |b| {
            let summary = &b.summary;
            let state = if summary.paused {
                tr("paused")
            } else {
                phase(summary.phase)
            };
            format!(
                "{} · {} {}{}  {}",
                tr("settings_title"),
                state,
                if summary.automatic {
                    tr("automatic")
                } else {
                    String::new()
                },
                if s.read_only && !s.can_manage {
                    tr("readonly")
                } else {
                    String::new()
                },
                summary.title
            )
        },
    );
    let title = app
        .worktree_reminder
        .as_ref()
        .map_or_else(|| title.clone(), |note| format!("{note} · {title}"));
    let panel = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(t.border_active))
        .title(title)
        .style(Style::new().bg(t.bg_panel).fg(t.text_primary));
    let inner = panel.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(panel, area);
    if inner.width == 0 || inner.height < 3 {
        return;
    }
    let w = inner.width / TABS.len() as u16;
    for (i, key) in ["overview", "messages", "members", "graph", "raw", "usage"]
        .iter()
        .enumerate()
    {
        let tab = Rect::new(inner.x + i as u16 * w, inner.y, w, 1);
        let style = if s.tab == TABS[i] {
            Style::new().bg(t.bg_selection).fg(t.accent_user)
        } else {
            Style::new().fg(t.text_secondary)
        };
        frame.render_widget(
            Paragraph::new(format!("{} {}", i + 1, tr(key))).style(style),
            tab,
        );
        s.hits.push((tab, KeyCode::Char((b'1' + i as u8) as char)));
    }
    let footer_h =
        if s.tab == Tab::Members && s.batch.is_some() && inner.height > 8 && inner.width < 72 {
            3
        } else if inner.height > 8 {
            2
        } else {
            1
        };
    let mut body = Rect::new(
        inner.x,
        inner.y + 1,
        inner.width,
        inner.height - 1 - footer_h,
    );
    footer(
        frame,
        Rect::new(inner.x, body.bottom(), inner.width, footer_h),
        s,
        t,
    );
    if let Some(key) = &s.preview {
        if let Some(gfx) = app.graphics {
            use crate::render::image::{ImageState, layout};
            if let Some(ImageState::Ready(img)) = app.images.peek(key)
                && let Some(layout) = layout(img.size(), gfx.cell, body.width)
            {
                let rows = layout.rows.min(body.height);
                app.image_slots.push(crate::app::ImageSlot {
                    entry: 0,
                    source: crate::app::SlotSource::Image(key.clone()),
                    x: body.x,
                    y: body.y,
                    cols: layout.cols,
                    rows,
                    px: (layout.px.0, u32::from(rows) * gfx.cell.h),
                    hash: key.digest(),
                    placement_id: 1,
                });
            } else if let Some(ImageState::Failed(error)) = app.images.peek(key) {
                frame.render_widget(Paragraph::new(error.to_string()), body);
            }
        } else {
            frame.render_widget(Paragraph::new(tr("no_graphics")), body);
        }
        return;
    }
    let mut r = Rows {
        width: usize::from(body.width),
        lines: Vec::new(),
        targets: Vec::new(),
        anchor: None,
    };
    if let Some(error) = s.error.as_ref().or_else(|| s.view.as_ref()?.error.as_ref()) {
        r.line(error, t.accent_error);
    }
    if let Some(b) = &s.view {
        match s.tab {
            Tab::Overview => overview(s, b, &mut r, t),
            Tab::Members => roster(s, b, &mut r, t),
            Tab::Messages => messages(s, b, &mut r, t, body.height as usize),
            Tab::Usage => {
                if let Some(usage) = &app.session_usage
                    && let Some(swarm) = usage
                        .swarm
                        .as_ref()
                        .filter(|u| u.swarm_id == b.summary.swarm_id)
                {
                    r.line(
                        format!(
                            "{}  {} tokens",
                            t!("tui.usage.title"),
                            usage
                                .total
                                .input_tokens
                                .saturating_add(usage.total.output_tokens)
                        ),
                        t.text_primary,
                    );
                    for line in super::super::usage::swarm_lines(swarm, &app.models, r.width) {
                        let color = if line.starts_with(' ') {
                            t.text_secondary
                        } else {
                            t.accent_model
                        };
                        r.line(line, color);
                    }
                } else {
                    r.line(tr("none"), t.text_secondary);
                }
            }
            Tab::Graph => {
                graph(s, b, &mut r, t);
                s.slider = Rect::new(body.x, body.bottom() - 1, body.width, 1);
                body.height -= 1;
                let n = usize::from(body.width - 1);
                let pos = s
                    .step
                    .map_or(n, |i| i * n / s.posts.len().saturating_sub(1).max(1))
                    .min(n);
                frame.render_widget(
                    Paragraph::new(format!("{}●{}", "━".repeat(pos), "─".repeat(n - pos)))
                        .style(Style::new().fg(t.accent_model)),
                    s.slider,
                );
            }
            Tab::Raw => {
                s.max_scroll = s
                    .raw
                    .lines()
                    .count()
                    .saturating_sub(usize::from(body.height));
                s.scroll = s.scroll.min(s.max_scroll);
                for line in s.raw.lines().skip(s.scroll).take(body.height as usize) {
                    r.lines.push(Line::raw(line.to_owned()));
                }
            }
        }
    } else {
        r.line(
            if s.flight || app.prompt_running {
                tr("planning")
            } else {
                tr("guide")
            },
            t.text_secondary,
        );
    }
    let height = body.height as usize;
    let mut offset = 0;
    if s.tab != Tab::Raw {
        let anchor = r.anchor.map_or(0, |line| line.saturating_sub(height / 3));
        let max = r.lines.len().saturating_sub(height);
        s.max_scroll = max.saturating_sub(anchor);
        s.scroll = s.scroll.min(s.max_scroll);
        offset = (anchor + s.scroll).min(max);
    }
    for (row, index) in r.targets {
        if (offset..offset + height).contains(&row) {
            s.rows.push((
                Rect::new(body.x, body.y + (row - offset) as u16, body.width, 1),
                index,
            ));
        }
    }
    for (i, line) in r.lines.into_iter().skip(offset).take(height).enumerate() {
        frame.render_widget(line, Rect::new(body.x, body.y + i as u16, body.width, 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_line_clamps_long_text_with_ellipsis_and_expands_on_demand() {
        let mut r = Rows {
            width: 20,
            lines: Vec::new(),
            targets: Vec::new(),
            anchor: None,
        };
        let long = "第一行说明\n第二行说明\n第三行说明\n第四行说明\n第五行说明";
        assert!(r.fold_line(long, 3, false, Color::White));
        assert_eq!(r.lines.len(), 3);
        let last = r.lines[2].to_string();
        assert!(
            last.ends_with('…'),
            "expected trailing ellipsis, got {last:?}"
        );
        assert!(last.width() <= 20);

        r.lines.clear();
        assert!(r.fold_line(long, 3, true, Color::White));
        assert_eq!(r.lines.len(), 5);

        r.lines.clear();
        assert!(!r.fold_line("短文本", 3, false, Color::White));
        assert_eq!(r.lines.len(), 1);
    }
}
