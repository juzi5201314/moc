//! 收件人和可见性在发布时冻结。界面分页与模型的连续已读前缀互不影响。

use std::collections::BTreeSet;

use moc_protocol::methods::{
    SwarmChannel, SwarmEvidence, SwarmKind, SwarmMember, SwarmMessage, SwarmMessagesParams,
    SwarmMessagesResult, SwarmPhase, SwarmStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, MAIN, invalid, stale};
use crate::CoreError;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Post {
    pub message: SwarmMessage,
    pub(super) visible: Vec<String>,
}

const EVIDENCE_TAGS: [&str; 6] = [
    "[done]",
    "[review]",
    "[risk]",
    "[blocked]",
    "[user]",
    "[stall]",
];

const EVIDENCE_MAX_CHARS: usize = 600;
const RECENT_MAX_CHARS: usize = 140;
const MEMBER_POST_MAX_CHARS: usize = 180;

fn word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

/// 剥离正文开头连续的 `@name` / `@#channel` 点名串与常见标点分隔。
pub(super) fn strip_leading_mentions(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        let Some(after_at) = trimmed.strip_prefix('@') else {
            return trimmed;
        };
        let body = after_at.strip_prefix('#').unwrap_or(after_at);
        let len = body
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .unwrap_or(body.len());
        if len == 0 {
            return trimmed;
        }
        let rest = &body[len..];
        text = rest
            .strip_prefix(',')
            .or_else(|| rest.strip_prefix(':'))
            .or_else(|| rest.strip_prefix('，'))
            .or_else(|| rest.strip_prefix('：'))
            .unwrap_or(rest);
    }
}

/// 仅识别剥离前导点名后位于正文开头的结构化标签，避免正文中顺口提及 `[done]` 等字样被误判。
pub(super) fn leading_evidence_tag(text: &str) -> Option<&'static str> {
    let head = strip_leading_mentions(text);
    EVIDENCE_TAGS.into_iter().find(|tag| head.starts_with(tag))
}

pub(super) fn is_brief_post(msg: &SwarmMessage) -> bool {
    if msg.brief {
        return true;
    }
    let text = &msg.text;
    text.contains("\nWrite scope (not a lock): ")
        || (text.starts_with('@')
            && leading_evidence_tag(text).is_none()
            && text.contains("\nWrite scope: "))
}

/// 按自然边界安全截断文本并在发生截断时补省略号，避免在单词、标识符或数字中间硬切断。
pub(super) fn truncate_clean(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.char_indices();
    let Some((limit_byte, _)) = chars.nth(max_chars) else {
        return trimmed.to_owned();
    };
    let slice = &trimmed[..limit_byte];
    let min_chars = max_chars * 7 / 10;
    let boundary = slice
        .char_indices()
        .enumerate()
        .filter(|(idx, _)| *idx >= min_chars)
        .filter_map(|(_, (byte_idx, ch))| {
            if ch.is_whitespace() {
                Some(byte_idx)
            } else if matches!(
                ch,
                '。' | '；'
                    | '，'
                    | '、'
                    | '！'
                    | '？'
                    | '）'
                    | '】'
                    | '》'
                    | '.'
                    | ';'
                    | ','
                    | ')'
                    | ']'
            ) {
                Some(byte_idx + ch.len_utf8())
            } else {
                None
            }
        })
        .last()
        .unwrap_or(limit_byte);
    let cut = slice[..boundary]
        .trim_end()
        .trim_end_matches(['(', '[', '（', '【', '-', '/', '·']);
    format!("{}…", cut.trim_end())
}

pub(super) fn format_evidence(actor: &str, text: &str) -> String {
    format!("{actor}: {}", truncate_clean(text, EVIDENCE_MAX_CHARS))
}

fn strip_brief_meta(text: &str) -> &str {
    let mut cut = text.len();
    for marker in ["\nWrite scope (not a lock): ", "\nWrite scope: "] {
        if let Some(idx) = text.find(marker) {
            cut = cut.min(idx);
        }
    }
    if text.starts_with('@') && leading_evidence_tag(text).is_none() {
        for marker in ["\nDependencies: ", "\nAcceptance: "] {
            if let Some(idx) = text.find(marker) {
                cut = cut.min(idx);
            }
        }
    }
    &text[..cut]
}

/// 去掉常见行内 Markdown 装饰（反引号与加粗标记）并压平空白，避免列表预览残留原始符号。
fn compact_plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut need_space = false;
    while let Some(ch) = chars.next() {
        if ch == '`' {
            continue;
        }
        if ch == '*' && chars.peek() == Some(&'*') {
            chars.next();
            continue;
        }
        if ch.is_whitespace() {
            if !out.is_empty() {
                need_space = true;
            }
            continue;
        }
        if need_space {
            out.push(' ');
            need_space = false;
        }
        out.push(ch);
    }
    out
}

pub(super) fn format_recent(actor: &str, text: &str) -> String {
    let clipped = strip_brief_meta(text);
    let body = strip_leading_mentions(clipped);
    let source = if body.is_empty() { clipped } else { body };
    let compact = compact_plain_text(source);
    format!("@{actor} · {}", truncate_clean(&compact, RECENT_MAX_CHARS))
}

/// 精炼单条成员发言为只读单行摘要：去掉启动简报尾段、前导点名、结构化标签与行内 Markdown 符号。
pub(super) fn format_member_post(text: &str) -> String {
    let clipped = strip_brief_meta(text);
    let mut body = strip_leading_mentions(clipped);
    if let Some(tag) = EVIDENCE_TAGS.into_iter().find(|tag| body.starts_with(tag)) {
        body = strip_leading_mentions(
            body[tag.len()..].trim_start_matches([':', '：', '-', '—', ' ']),
        );
    }
    let source = if body.is_empty() { clipped } else { body };
    let compact = compact_plain_text(source);
    truncate_clean(&compact, MEMBER_POST_MAX_CHARS)
}

/// 为当前处于 Working 且尚未产生工具活动的成员提取最新唤醒帖摘要，避免前端闪回更早的帖子。
pub(super) fn wake_summaries(
    posts: &[Post],
    members: &[SwarmMember],
    last_by_author: &std::collections::HashMap<&str, (u64, String)>,
) -> std::collections::HashMap<String, String> {
    let mut pending: Vec<(&str, u64, bool)> = members
        .iter()
        .filter(|m| {
            m.status == SwarmStatus::Working
                && !m.suspended
                && m.kind.is_some_and(|k| !k.auxiliary())
        })
        .map(|m| {
            let last_seq = last_by_author
                .get(m.name.as_str())
                .map_or(0, |(seq, _)| *seq);
            (
                m.name.as_str(),
                m.waiting_since.max(last_seq),
                m.mentions_only,
            )
        })
        .collect();
    let mut out = std::collections::HashMap::new();
    if pending.is_empty() {
        return out;
    }
    let min_wake_from = pending.iter().map(|(_, seq, _)| *seq).min().unwrap_or(0);
    for post in posts.iter().rev() {
        let msg = &post.message;
        if msg.seq <= min_wake_from {
            break;
        }
        if msg.control {
            continue;
        }
        let mut idx = 0;
        let mut body: Option<String> = None;
        while idx < pending.len() {
            let (name, wake_from, mentions_only) = pending[idx];
            if msg.seq > wake_from && post.addressed(name, mentions_only) {
                let text = body.get_or_insert_with(|| format_member_post(&msg.text));
                let line = if text.is_empty() {
                    format!("#{} from @{}", msg.seq, msg.author)
                } else {
                    format!("#{} from @{}: {text}", msg.seq, msg.author)
                };
                out.insert(
                    name.to_owned(),
                    truncate_clean(&line, MEMBER_POST_MAX_CHARS),
                );
                pending.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
        if pending.is_empty() {
            break;
        }
    }
    out
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(word)
}

/// 跳过围栏代码块与行内反引号代码跨度，提取正文中的 `@name` / `@#channel` 引用（小写）。
fn addresses(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut out = BTreeSet::new();
    let mut i = 0;
    let mut line_start = true;
    let mut fence: Option<(u8, usize)> = None;

    while i < bytes.len() {
        if line_start {
            let mut indent = 0;
            while i + indent < bytes.len() && indent < 3 && bytes[i + indent] == b' ' {
                indent += 1;
            }
            let pos = i + indent;
            if pos < bytes.len() && matches!(bytes[pos], b'`' | b'~') {
                let ch = bytes[pos];
                let mut len = 0;
                while pos + len < bytes.len() && bytes[pos + len] == ch {
                    len += 1;
                }
                if len >= 3 {
                    let line_end = text[pos + len..]
                        .find('\n')
                        .map_or(bytes.len(), |off| pos + len + off);
                    let rest = &text[pos + len..line_end];
                    if let Some((f_ch, f_len)) = fence {
                        if ch == f_ch && len >= f_len && rest.trim().is_empty() {
                            fence = None;
                        }
                        i = (line_end + 1).min(bytes.len());
                        line_start = true;
                        continue;
                    } else if ch == b'~' || !rest.contains('`') {
                        fence = Some((ch, len));
                        i = (line_end + 1).min(bytes.len());
                        line_start = true;
                        continue;
                    }
                }
            }
            if fence.is_some() {
                i = text[i..].find('\n').map_or(bytes.len(), |off| i + off + 1);
                line_start = true;
                continue;
            }
        }

        let b = bytes[i];
        if b == b'\n' {
            i += 1;
            line_start = true;
            continue;
        }
        line_start = false;

        if b == b'`' {
            let mut n = 0;
            while i + n < bytes.len() && bytes[i + n] == b'`' {
                n += 1;
            }
            if let Some(close_end) = find_closing_backticks(bytes, i + n, n) {
                i = close_end;
                continue;
            }
            i += n;
            continue;
        }

        if b == b'@' {
            if !text[..i].chars().next_back().is_some_and(word) {
                let suffix = &text[i + 1..];
                let token = suffix.strip_prefix('#').unwrap_or(suffix);
                if let Some(name) = token.split(|c| !word(c)).next()
                    && !name.is_empty()
                {
                    let raw = &suffix[..suffix.len() - token.len() + name.len()];
                    out.insert(raw.to_lowercase());
                }
            }
            i += 1;
            continue;
        }

        // 所有分隔符均为 ASCII，步进 1 字节不会误命中 UTF-8 多字节序列内部字节。
        i += 1;
    }
    out
}

/// 在当前段落内查找长度恰好等于 `n` 的闭合反引号串，返回闭合串之后的字节下标。
fn find_closing_backticks(bytes: &[u8], mut i: usize, n: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            // 空行（段落结束）停止匹配，防止孤立反引号吞噬后续段落中的 @提及。
            let mut next = i + 1;
            while next < bytes.len() && matches!(bytes[next], b' ' | b'\t' | b'\r') {
                next += 1;
            }
            if next < bytes.len() && bytes[next] == b'\n' {
                return None;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'`' {
            let mut run = 0;
            while i + run < bytes.len() && bytes[i + run] == b'`' {
                run += 1;
            }
            if run == n {
                return Some(i + run);
            }
            i += run;
            continue;
        }
        i += 1;
    }
    None
}

pub(super) fn matches(name: &str, target: &str) -> bool {
    name == target
        || name
            .strip_prefix(target)
            .and_then(|s| s.strip_prefix('-'))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn matches_group(m: &SwarmMember, tokens: &BTreeSet<String>) -> bool {
    if m.kind.is_some_and(SwarmKind::auxiliary) {
        return false;
    }
    let group = m.group.trim().to_lowercase();
    !group.is_empty()
        && !group.starts_with('#')
        && !matches!(group.as_str(), "all" | COORDINATOR)
        && !matches(&group, "monitor")
        && tokens.contains(&group)
}

pub(super) fn active(m: &SwarmMember) -> bool {
    m.status != SwarmStatus::Killed
}

fn sees_all(m: &SwarmMember) -> bool {
    m.kind.is_none_or(SwarmKind::auxiliary)
}

impl Post {
    fn visible_to(&self, name: &str) -> bool {
        matches(name, "monitor") || self.visible.iter().any(|n| n == name)
    }
    pub(super) fn incoming(&self, name: &str) -> bool {
        !self.message.control && self.message.author != name && self.visible_to(name)
    }

    fn addressed(&self, name: &str, mentions_only: bool) -> bool {
        self.incoming(name) && (!mentions_only || self.message.recipients.iter().any(|n| n == name))
    }
}

impl State {
    pub fn member(&self, name: &str) -> Result<&SwarmMember, CoreError> {
        self.view
            .members
            .iter()
            .find(|m| m.name == name && active(m))
            .ok_or_else(stale)
    }

    pub fn member_mut(&mut self, name: &str) -> Result<&mut SwarmMember, CoreError> {
        self.view
            .members
            .iter_mut()
            .find(|m| m.name == name && active(m))
            .ok_or_else(stale)
    }

    pub fn allowed(&self, actor: &str, target: &str, self_allowed: bool) -> Result<(), CoreError> {
        let m = self.member(target)?;
        if actor == COORDINATOR || (self_allowed && actor == target) || m.recruiter == actor {
            Ok(())
        } else {
            Err(invalid(
                "Only the coordinator or recruiter can manage this member.",
            ))
        }
    }

    pub fn channel_active(&self, name: &str) -> bool {
        self.view
            .channels
            .iter()
            .any(|c| c.name == name && !c.archived)
    }

    /// 是否仍存在未移除的非辅助工蜂（含 `Waiting` / `Stopped` / `Working`）。
    pub(super) fn has_active_workers(&self) -> bool {
        self.view
            .members
            .iter()
            .any(|m| active(m) && m.kind.is_some_and(|k| !k.auxiliary()))
    }

    /// 返回当前仍在工作或存在可投递邮件的非辅助活跃工蜂名（供 `[done]` 收尾时提示协调者）。
    pub(super) fn still_active_workers(&self) -> Vec<String> {
        self.view
            .members
            .iter()
            .filter(|m| {
                active(m)
                    && m.kind.is_some_and(|k| !k.auxiliary())
                    && (m.status == SwarmStatus::Working
                        || (!m.suspended
                            && m.status != SwarmStatus::Stopped
                            && self.mail.contains_key(&m.name)))
            })
            .map(|m| m.name.clone())
            .collect()
    }
}

impl Tx {
    pub fn control_post(&mut self, actor: &str, text: String) {
        self.state.view.summary.head += 1;
        self.posts.push(Post {
            message: SwarmMessage {
                seq: self.state.view.summary.head,
                at_ms: crate::session::store::now_ms(),
                author: actor.into(),
                channel: MAIN.into(),
                control: true,
                text,
                recipients: Vec::new(),
                broadcast: false,
                screenshot: None,
                brief: false,
            },
            visible: Vec::new(),
        });
    }

    pub fn channel(
        &mut self,
        actor: &str,
        op: &str,
        channel: &str,
        target: &str,
    ) -> Result<(), CoreError> {
        if !valid_name(channel) || channel == MAIN {
            return Err(invalid("Choose a valid non-main channel."));
        }
        if op != "create" && !self.state.channel_active(channel) {
            return Err(invalid("Unknown or archived channel."));
        }
        match op {
            "create" if actor == COORDINATOR => {
                if self.state.view.channels.iter().any(|c| c.name == channel) {
                    return Err(invalid("Channel names cannot be reused."));
                }
                self.state.view.channels.push(SwarmChannel {
                    name: channel.into(),
                    archived: false,
                });
            }
            "archive" if actor == COORDINATOR => {
                for c in &mut self.state.view.channels {
                    if c.name == channel {
                        c.archived = true;
                    }
                }
                for m in &mut self.state.view.members {
                    m.channels.retain(|c| c != channel);
                }
            }
            "subscribe" | "unsubscribe" => {
                self.state.allowed(actor, target, true)?;
                let m = self.state.member_mut(target)?;
                m.channels.retain(|c| c != channel);
                if op == "subscribe" {
                    m.channels.push(channel.into());
                }
            }
            _ => {
                return Err(invalid(
                    "Only the coordinator can create or archive channels.",
                ));
            }
        }
        self.control_post(actor, format!("{op} #{channel} {target}"));
        Ok(())
    }

    pub fn post(
        &mut self,
        actor: &str,
        channel: Option<&str>,
        text: String,
        screenshot: Option<String>,
        brief: bool,
    ) -> Result<u64, CoreError> {
        let sender = self.state.member(actor)?;
        let is_monitor = sender.kind == Some(SwarmKind::Monitor);
        let channel = channel
            .or_else(|| sender.channels.first().map(String::as_str))
            .unwrap_or(MAIN)
            .to_lowercase();
        if !self.state.channel_active(&channel) || text.trim().is_empty() {
            return Err(invalid("Post nonempty text to an active channel."));
        }
        let tokens = if brief {
            text.split_once(' ')
                .map_or_else(BTreeSet::new, |(target, _)| addresses(target))
        } else {
            addresses(&text)
        };
        if tokens.contains("#main") {
            return Err(invalid("Use @all, not @#main."));
        }
        let broadcast = tokens.contains("all");
        let channels: Vec<&str> = tokens
            .iter()
            .filter_map(|s| s.strip_prefix('#'))
            .filter(|c| self.state.channel_active(c))
            .collect();
        if sender.kind == Some(SwarmKind::Monitor) {
            self.check_stall(&text, &tokens)?;
        }
        let mut recipients = Vec::new();
        let mut visible = Vec::new();
        let seq = self.state.view.summary.head + 1;
        for m in self.state.view.members.iter_mut().filter(|m| active(m)) {
            if m.name == actor {
                if !brief {
                    m.posts += 1;
                }
                visible.push(m.name.clone());
                continue;
            }
            let explicit = tokens.iter().any(|t| matches(&m.name, t))
                || (!brief && matches_group(m, &tokens))
                || channels
                    .iter()
                    .any(|c| sees_all(m) || m.channels.iter().any(|s| s == c));
            let addressed = broadcast || explicit;
            if addressed {
                recipients.push(m.name.clone());
            }
            if addressed || sees_all(m) || channel == MAIN || m.channels.contains(&channel) {
                visible.push(m.name.clone());
                m.unread += 1;
                let skip_broadcast_wake = broadcast
                    && !explicit
                    && m.mentions_only
                    && m.done
                    && m.status == SwarmStatus::Waiting
                    && m.kind.is_some_and(|k| !k.auxiliary());
                if (addressed || !m.mentions_only)
                    && !skip_broadcast_wake
                    && !brief
                    && !m.suspended
                    && (actor == COORDINATOR
                        || self.state.view.summary.phase == SwarmPhase::Running)
                    && m.status != SwarmStatus::Stopped
                    && m.kind != Some(SwarmKind::Monitor)
                {
                    if !is_monitor
                        && addressed
                        && !broadcast
                        && m.kind.is_some_and(|k| !k.auxiliary())
                    {
                        m.done = false;
                    }
                    self.state
                        .mail
                        .entry(m.name.clone())
                        .or_insert(Delivery::Board);
                }
            }
        }
        let view = &mut self.state.view;
        if !brief {
            if let Some(tag) = leading_evidence_tag(&text) {
                view.decisions.push(SwarmEvidence {
                    seq,
                    text: format_evidence(actor, &text),
                });
                if view.decisions.len() > 64 {
                    view.decisions.remove(0);
                }
                if let Some(sender) = view.members.iter_mut().find(|m| {
                    m.name == actor && active(m) && m.kind.is_some_and(|k| !k.auxiliary())
                }) {
                    if tag == "[done]" {
                        sender.done = true;
                    } else if matches!(tag, "[blocked]" | "[risk]") {
                        sender.done = false;
                    }
                }
            }
            let only_killed_mentions = !broadcast
                && recipients.is_empty()
                && channels.is_empty()
                && tokens.iter().all(|t| {
                    view.members
                        .iter()
                        .any(|m| m.status == SwarmStatus::Killed && matches(&m.name, t))
                });
            if actor == COORDINATOR
                && text.trim_start().starts_with("[done]")
                && only_killed_mentions
            {
                view.summary.phase = SwarmPhase::Complete;
                self.state.mail.clear();
            } else if actor == COORDINATOR && !recipients.is_empty() {
                view.summary.phase = SwarmPhase::Running;
            }
            if view
                .members
                .iter()
                .any(|m| active(m) && m.name == actor && m.kind != Some(SwarmKind::Monitor))
            {
                self.state.watch.progress(seq);
            }
        }
        view.summary.head = seq;
        self.posts.push(Post {
            message: SwarmMessage {
                seq,
                author: actor.into(),
                channel,
                text,
                screenshot,
                recipients,
                broadcast,
                at_ms: crate::session::store::now_ms(),
                control: false,
                brief,
            },
            visible,
        });
        Ok(seq)
    }

    /// 只有模型实际收到的完整帖子可进入已读集合。跳读和频道筛选都不能跨过未读缺口。
    pub fn mark_read(&mut self, actor: &str, posts: &[SwarmMessage]) -> Result<(), CoreError> {
        let ahead = self.state.ahead.entry(actor.into()).or_default();
        let m = self
            .state
            .view
            .members
            .iter_mut()
            .find(|m| m.name == actor)
            .ok_or_else(stale)?;
        for post in posts {
            if post.seq > m.processed
                && self
                    .store
                    .post_by_seq(post.seq)
                    .is_some_and(|p| p.incoming(actor))
                && ahead.insert(post.seq)
            {
                m.unread = m.unread.saturating_sub(1);
            }
        }
        for post in self.store.posts_after(m.processed) {
            if post.incoming(actor) && !ahead.remove(&post.message.seq) {
                break;
            }
            m.processed = post.message.seq;
        }
        if matches!(self.state.mail.get(actor), Some(Delivery::Board))
            && !self
                .store
                .posts_after(m.processed)
                .iter()
                .any(|p| p.addressed(actor, m.mentions_only) && !ahead.contains(&p.message.seq))
        {
            self.state.mail.remove(actor);
        }
        Ok(())
    }

    pub fn wait(
        &mut self,
        actor: &str,
        since: Option<u64>,
        mentions_only: bool,
    ) -> Result<Option<u64>, CoreError> {
        let m = self.state.member(actor)?;
        let cursor = since.unwrap_or(m.processed).min(m.processed);
        let ahead = self.state.ahead.get(actor);
        // 此前在监听全部可见帖时被新帖唤醒，未读完该帖前不得直接切回 mentions_only=true 将其跳过。
        let effective_mentions_only = mentions_only && m.mentions_only;
        if let Some(post) = self.store.posts_after(cursor).iter().find(|p| {
            p.message.seq > m.processed
                && p.addressed(actor, effective_mentions_only)
                && !ahead.is_some_and(|read| read.contains(&p.message.seq))
        }) {
            return Ok(Some(post.message.seq));
        }
        let head = self.state.view.summary.head;
        let m = self.state.member_mut(actor)?;
        m.mentions_only = mentions_only;
        m.waiting_since = head;
        if matches!(self.state.mail.get(actor), Some(Delivery::Board)) {
            self.state.mail.remove(actor);
        }
        Ok(None)
    }

    pub fn messages(
        &self,
        q: &SwarmMessagesParams,
        actor: Option<&str>,
        budget: usize,
    ) -> SwarmMessagesResult {
        let limit = q.limit.unwrap_or(200).clamp(1, 500);
        let start_seq = q
            .seq
            .or_else(|| q.since.map(|n| n.saturating_add(1)))
            .unwrap_or(1);
        let end_seq = q
            .seq
            .or_else(|| q.before.map(|n| n.saturating_sub(1)))
            .unwrap_or(u64::MAX);
        let slice = self.store.posts_range(start_seq, end_seq);
        let filter = q.search.as_ref().map(|s| s.to_lowercase());
        let matches = |p: &&Post| {
            let m = &p.message;
            (q.seq.is_some() || m.control || actor.is_none_or(|a| p.visible_to(a)))
                && (!q.screenshots || m.screenshot.is_some())
                && q.channel.as_ref().is_none_or(|c| *c == m.channel)
                && q.author.as_ref().is_none_or(|a| *a == m.author)
                && q.recipient
                    .as_ref()
                    .is_none_or(|r| m.recipients.contains(r))
                && filter
                    .as_deref()
                    .is_none_or(|s| m.text.to_lowercase().contains(s))
        };
        let backwards = q.since.is_none();
        let mut items = slice.iter().filter(matches);
        let mut result = SwarmMessagesResult {
            summary: self.state.view.summary.clone(),
            messages: Vec::new(),
            more: false,
            gif: None,
            preview: None,
        };
        let mut remaining = budget;
        while let Some(post) = if backwards {
            items.next_back()
        } else {
            items.next()
        } {
            if result.messages.len() == limit {
                result.more = true;
                break;
            }
            let bytes = serde_json::to_vec(&post.message)
                .expect("消息可序列化")
                .len()
                + 1;
            if bytes > remaining {
                result.more = true;
                break;
            }
            remaining -= bytes;
            result.messages.push(post.message.clone());
        }
        if backwards {
            result.messages.reverse();
        }
        result
    }

    pub fn status(&self, offset: usize, limit: usize) -> Value {
        let view = &self.state.view;
        json!({"summary": view.summary, "goal":view.goal, "channels": view.channels,
            "members": view.members.iter().skip(offset).take(limit).collect::<Vec<_>>(),
            "total":view.members.len(),
            "slots": {"used": self.state.count(), "max": view.max_members},
            "workspaces": self.state.workspace_status(),
            "warnings":view.warnings, "error":view.error,
            "open_board":{"command":"/swarm", "session_id":self.root,"swarm_id":view.summary.swarm_id}})
    }
}
