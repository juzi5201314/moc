//! 每个群使用滚动定界存储，严格限制磁盘占用上限，避免长跑蜂群日志无限膨胀：
//! - `<swarm_id>.state.{0,1}.zst`：双槽乒乓 zstd 压缩的最新状态快照（先写对侧槽再提交根会话，崩坏时旧槽完好）；
//! - `<swarm_id>.base.{0,1}.zst`：滚动压缩后的最近帖子与幂等键基线（受帖数与字节双上限约束）；
//! - `<swarm_id>.jsonl`：仅追加本代际内的轻量 `Delta`（不含 `State`），空提交零写入；超阈值自动滚转并截断清零。
//!
//! 同时完整兼容读取历史单文件 `Delta\nState\n` 日志，并在下次提交时自动滚转瘦身。

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use moc_protocol::methods::{SessionUpdate, SwarmBoard, SwarmPhase, SwarmStatus, SwarmSummary};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::board::{Post, truncate_clean};
use super::monitor::Watch;
use super::{invalid, stale};
use crate::CoreError;
use crate::service::CoreInner;
use crate::service::operation::ClientCapabilitySnapshot;
use crate::session::SessionRecord;
use crate::session::entries::EntryPayload;

/// 增量日志 `.jsonl` 滚转阈值（1 MiB）：超过后压缩进滚动基线并原子清零 `.jsonl`。
const ROLL_LOG_BYTES: u64 = 1024 * 1024;
/// 滚动窗口最多保留的最新帖子数。
const MAX_RETAINED_POSTS: usize = 300;
/// 滚动窗口保留帖子的未压缩 JSON 字节硬上限（1 MiB，zstd 压缩后约 200–350 KiB）。
const MAX_RETAINED_POST_BYTES: usize = 1024 * 1024;
/// 滚动窗口最多保留的幂等调用键数量。
const MAX_RETAINED_CALLS: usize = 1024;
/// 滚转滞回余量：窗口满载后摊销压缩成本，避免每发一帖都重写基线。
const ROLL_POSTS_HYSTERESIS: usize = 64;
const ROLL_BYTES_HYSTERESIS: usize = 256 * 1024;
const ROLL_CALLS_HYSTERESIS: usize = 256;
/// 名册中最多保留的已淘汰（`killed`）历史成员数，防止状态快照随运行天数无限增长。
const MAX_KILLED_MEMBERS: usize = 128;
/// 已淘汰成员简报的最大保留字符数（完整简报保留在对应子会话首条消息中）。
const KILLED_BRIEF_MAX_CHARS: usize = 240;
/// 蜂群状态与基线快照的 zstd 压缩等级：1 级兼顾亚毫秒写入与 ~4× 压缩率。
const ZSTD_LEVEL: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    start: u64,
    snapshot: u64,
    end: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub summary: SwarmSummary,
    pub position: Position,
    pub previous: Option<Position>,
    pub sessions: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Delivery {
    Brief,
    Board,
    Job,
    Task(String),
    Retry,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct State {
    pub view: SwarmBoard,
    pub overrides: BTreeMap<String, String>,
    pub mail: BTreeMap<String, Delivery>,
    /// 提示开始与输入写入跨两个日志。只有输入尚未追加时才需要补送原文。
    #[serde(default)]
    pub delivering: BTreeMap<String, (usize, Delivery)>,
    /// 跳读只标记实际读出的帖子；连续前缀推进时收回稀疏项。
    pub ahead: BTreeMap<String, BTreeSet<u64>>,
    pub watch: Watch,
    /// 已向协调者发过一次性故障通知的成员名与模型选择器，避免同一次故障反复唤醒协调者刷爆上下文。
    #[serde(default)]
    pub notified_failed_members: BTreeSet<String>,
    #[serde(default)]
    pub notified_failed_models: BTreeSet<String>,
    #[serde(default)]
    pub workspaces: BTreeMap<String, super::workspace::Task>,
}

#[derive(Serialize, Deserialize)]
struct Delta {
    parent: Option<Position>,
    posts: Vec<Post>,
    call: Option<String>,
}

/// 压缩状态快照：存放在 `<swarm_id>.state.{0,1}.zst` 双槽中，按 `revision & 1` 乒乓覆盖。
#[derive(Serialize, Deserialize)]
struct StateCheckpoint {
    position: Position,
    /// 本代际 `.jsonl` 中最近一条非空 `Delta` 的字节范围；空提交不写 `.jsonl` 并直接复用此指针。
    #[serde(default)]
    last_delta: Option<Position>,
    /// 关联的滚动基线代际（0 表示尚无 `.base.*.zst`）。
    #[serde(default)]
    base_generation: u64,
    state: State,
}

/// 滚动裁剪后的基线检查点：存放在 `<swarm_id>.base.{0,1}.zst`，按 `generation & 1` 乒乓替换。
#[derive(Serialize, Deserialize)]
struct BaseCheckpoint {
    generation: u64,
    head: u64,
    posts: Vec<Post>,
    calls: Vec<String>,
}

/// 仅在本进程显式开始、批准或恢复时布防。重连到同一运行时不会另起计时器。
#[derive(Default)]
pub(crate) struct Store {
    commit: Option<Commit>,
    data: Option<State>,
    pub(super) posts: Vec<Post>,
    /// `posts` 的累计序列化字节估算，用于 O(1) 判断是否触发滚动裁剪。
    posts_bytes: usize,
    calls: HashSet<String>,
    /// 按插入顺序记录幂等调用键，滚转时 FIFO 淘汰最早条目。
    call_order: VecDeque<String>,
    base_generation: u64,
    last_delta: Option<Position>,
    pub(super) live: Option<ClientCapabilitySnapshot>,
    pub(super) frozen: HashSet<String>,
    pub(super) timer: Option<CancellationToken>,
    pub(super) running: HashSet<String>,
    pub(super) preparing: bool,
    /// 正在 `AgentSupervisor` 后台队列中静默等待自动恢复的工蜂子会话 ID。
    pub(super) recovering: HashSet<String>,
    pub(super) blocked: HashSet<String>,
    /// 只有正在正常收尾的同一次操作才能自动批准，绝不序列化这项资格。
    pub(super) submitted_by: Option<String>,
}

impl Drop for Store {
    fn drop(&mut self) {
        self.disarm();
    }
}

impl Store {
    pub(super) fn session_ids(&self) -> impl Iterator<Item = &String> {
        self.commit.iter().flat_map(|commit| &commit.sessions)
    }
    pub(super) fn disarm(&mut self) {
        self.live = None;
        self.submitted_by = None;
        self.recovering.clear();
        self.blocked.clear();
        if let Some(timer) = self.timer.take() {
            timer.cancel();
        }
    }

    /// 蜂群是否仍处于进程内活跃或布防态（运行中、自动恢复中、排队投递、待自动审批、监控计时或已布防的未收尾阶段）。
    ///
    /// 用于阻止空闲维护误回收根会话运行时而意外解除蜂群布防；
    /// 已完成（`Complete` 且无在途/待投递）、已暂停（`disarm`）或已关闭（`Off`）的蜂群可安全回收。
    pub(crate) fn keeps_runtime_alive(&self) -> bool {
        if !self.running.is_empty()
            || !self.recovering.is_empty()
            || !self.blocked.is_empty()
            || self.timer.is_some()
            || self.submitted_by.is_some()
        {
            return true;
        }
        if self.live.is_none() {
            return false;
        }
        let Some(state) = self.data.as_ref() else {
            // `live` 已置位但尚未写入内存状态时保守保留。
            return true;
        };
        !state.mail.is_empty()
            || matches!(
                state.view.summary.phase,
                SwarmPhase::Planning | SwarmPhase::Running
            )
    }

    /// O(1) 按帖子序号定位；兼容滚动窗口裁剪后首帖序号大于 1 的场景。
    pub(super) fn post_by_seq(&self, seq: u64) -> Option<&Post> {
        let first = self.posts.first()?.message.seq;
        let idx = usize::try_from(seq.checked_sub(first)?).ok()?;
        let post = self.posts.get(idx)?;
        debug_assert_eq!(post.message.seq, seq);
        Some(post)
    }

    /// 返回序号严格大于 `after` 的连续尾部切片（O(1) 计算偏移，避免全表扫描）。
    pub(super) fn posts_after(&self, after: u64) -> &[Post] {
        let Some(first) = self.posts.first().map(|p| p.message.seq) else {
            return &[];
        };
        let start = after.saturating_add(1).saturating_sub(first);
        let idx = usize::try_from(start)
            .unwrap_or(self.posts.len())
            .min(self.posts.len());
        &self.posts[idx..]
    }

    /// 返回序号落在闭区间 `[start_seq, end_seq]`（1-indexed）内的连续切片。
    pub(super) fn posts_range(&self, start_seq: u64, end_seq: u64) -> &[Post] {
        let Some(first) = self.posts.first().map(|p| p.message.seq) else {
            return &[];
        };
        if end_seq < start_seq || end_seq < first {
            return &[];
        }
        let lo = usize::try_from(start_seq.saturating_sub(first))
            .unwrap_or(self.posts.len())
            .min(self.posts.len());
        let hi = usize::try_from(end_seq.saturating_sub(first).saturating_add(1))
            .unwrap_or(self.posts.len())
            .min(self.posts.len());
        &self.posts[lo..hi.max(lo)]
    }

    fn record_call(&mut self, call: String) {
        if self.calls.insert(call.clone()) {
            self.call_order.push_back(call);
        }
    }

    fn reset_history(&mut self) {
        self.posts.clear();
        self.posts_bytes = 0;
        self.calls.clear();
        self.call_order.clear();
        self.base_generation = 0;
        self.last_delta = None;
    }

    /// 只读提取当前蜂群的存活与已淘汰成员集合（供 `agent/list` 与 `session/attach` 投影，不改写磁盘）。
    pub(super) async fn project_agents(
        inner: &CoreInner,
        root: &str,
    ) -> Option<super::api::SwarmAgentProjection> {
        let record = inner.sessions.get(root).await.ok()?;
        let marker = record.state.lock().await.swarm.as_deref().cloned()?;
        let runtime = inner.runtime(root).await;
        let mut store = runtime.swarm.get_or_init(Default::default).lock().await;
        if store.commit.as_ref() != Some(&marker) {
            let record_clone = Arc::clone(&record);
            let loaded =
                moc_shared::task::spawn_blocking(move || Self::load(&record_clone, marker))
                    .await
                    .ok()?
                    .ok()?;
            *store = loaded;
        }
        let state = store.data.as_ref()?;
        let mut active_sessions = HashSet::new();
        let mut killed_sessions = HashSet::new();
        for member in &state.view.members {
            let Some(id) = &member.session_id else {
                continue;
            };
            if member.kind.is_none() {
                continue;
            }
            if member.status == SwarmStatus::Killed {
                killed_sessions.insert(id.clone());
            } else {
                active_sessions.insert(id.clone());
            }
        }
        Some(super::api::SwarmAgentProjection {
            phase: state.view.summary.phase,
            active_sessions,
            killed_sessions,
        })
    }

    pub(super) fn committed(
        record: &SessionRecord,
        commit: Commit,
    ) -> Result<Option<State>, CoreError> {
        Ok(Self::load(record, commit)?.data.take())
    }
    fn load(record: &SessionRecord, commit: Commit) -> Result<Self, CoreError> {
        let pos = commit.position;
        if pos.end > pos.snapshot {
            return Self::load_legacy(record, commit);
        }
        Self::load_v2(record, commit)
    }

    /// 兼容旧版单文件 `Delta\nState\n` 格式（`position.end > position.snapshot`）。
    fn load_legacy(record: &SessionRecord, commit: Commit) -> Result<Self, CoreError> {
        let mut store = Self::default();
        let mut file = File::open(path(record, &commit.summary)?)?;
        let pos = commit.position;
        let mut state = read_state(&mut file, pos.snapshot, pos.end)?;
        if state.view.summary != commit.summary {
            return Err(stale());
        }
        state.recompute_warnings();
        let mut next = Some(pos);
        let mut reversed_calls = Vec::new();
        while let Some(p) = next {
            let delta: Delta = read(&mut file, p.start, p.snapshot)?;
            if delta.parent.is_some_and(|parent| parent.end > p.start) {
                return Err(stale());
            }
            next = delta.parent;
            store.posts.extend(delta.posts.into_iter().rev());
            if let Some(call) = delta.call {
                reversed_calls.push(call);
            }
        }
        store.posts.reverse();
        for call in reversed_calls.into_iter().rev() {
            store.record_call(call);
        }
        verify_posts_continuity(&store.posts, commit.summary.head)?;
        store.posts_bytes = total_posts_bytes(&store.posts);
        store.commit = Some(commit);
        store.data = Some(state);
        Ok(store)
    }

    /// 读取新版滚动定界存储：状态槽 + 可选滚动基线 + 轻量 `.jsonl` 增量尾段。
    fn load_v2(record: &SessionRecord, commit: Commit) -> Result<Self, CoreError> {
        let mut store = Self::default();
        let state_file = state_slot_path(record, &commit.summary, commit.summary.revision)?;
        let checkpoint: StateCheckpoint = read_zstd_json(&state_file)?;
        if checkpoint.position != commit.position || checkpoint.state.view.summary != commit.summary
        {
            return Err(stale());
        }
        let mut state = checkpoint.state;
        state.recompute_warnings();
        if checkpoint.base_generation > 0 {
            let base_file = base_slot_path(record, &commit.summary, checkpoint.base_generation)?;
            let base: BaseCheckpoint = read_zstd_json(&base_file)?;
            if base.generation != checkpoint.base_generation {
                return Err(stale());
            }
            store.posts = base.posts;
            for call in base.calls {
                store.record_call(call);
            }
        }
        if let Some(last_delta) = checkpoint.last_delta {
            let mut file = File::open(path(record, &commit.summary)?)?;
            let file_len = file.metadata()?.len();
            let mut next = Some(last_delta);
            let mut tail_posts = Vec::new();
            let mut tail_calls = Vec::new();
            while let Some(p) = next {
                if p.snapshot > file_len || p.start >= p.snapshot {
                    return Err(stale());
                }
                let delta: Delta = read(&mut file, p.start, p.snapshot)?;
                if delta.parent.is_some_and(|parent| parent.snapshot > p.start) {
                    return Err(stale());
                }
                next = delta.parent;
                tail_posts.extend(delta.posts.into_iter().rev());
                if let Some(call) = delta.call {
                    tail_calls.push(call);
                }
            }
            tail_posts.reverse();
            store.posts.extend(tail_posts);
            for call in tail_calls.into_iter().rev() {
                store.record_call(call);
            }
        }
        verify_posts_continuity(&store.posts, commit.summary.head)?;
        store.posts_bytes = total_posts_bytes(&store.posts);
        store.base_generation = checkpoint.base_generation;
        store.last_delta = checkpoint.last_delta;
        store.commit = Some(commit);
        store.data = Some(state);
        Ok(store)
    }
}

fn swarm_dir(record: &SessionRecord, summary: &SwarmSummary) -> Result<PathBuf, CoreError> {
    if uuid::Uuid::parse_str(&summary.swarm_id).is_err() {
        return Err(stale());
    }
    Ok(record.paths.sidecar.join("swarm"))
}

fn path(record: &SessionRecord, summary: &SwarmSummary) -> Result<PathBuf, CoreError> {
    Ok(swarm_dir(record, summary)?.join(format!("{}.jsonl", summary.swarm_id)))
}

fn state_slot_path(
    record: &SessionRecord,
    summary: &SwarmSummary,
    revision: u64,
) -> Result<PathBuf, CoreError> {
    Ok(
        swarm_dir(record, summary)?.join(format!(
            "{}.state.{}.zst",
            summary.swarm_id,
            revision & 1
        )),
    )
}

fn base_slot_path(
    record: &SessionRecord,
    summary: &SwarmSummary,
    generation: u64,
) -> Result<PathBuf, CoreError> {
    Ok(swarm_dir(record, summary)?.join(format!(
        "{}.base.{}.zst",
        summary.swarm_id,
        generation & 1
    )))
}

fn post_json_bytes(post: &Post) -> usize {
    serde_json::to_vec(post).map_or(0, |buf| buf.len())
}

fn total_posts_bytes(posts: &[Post]) -> usize {
    posts.iter().map(post_json_bytes).sum()
}

fn verify_posts_continuity(posts: &[Post], head: u64) -> Result<(), CoreError> {
    if head == 0 {
        return if posts.is_empty() {
            Ok(())
        } else {
            Err(stale())
        };
    }
    let Some(last) = posts.last() else {
        return Err(stale());
    };
    if last.message.seq != head {
        return Err(stale());
    }
    let first_seq = posts[0].message.seq;
    if first_seq == 0 {
        return Err(stale());
    }
    for (idx, post) in posts.iter().enumerate() {
        if post.message.seq != first_seq.saturating_add(idx as u64) {
            return Err(stale());
        }
    }
    Ok(())
}

/// 按帖数与未压缩字节双上限从队首滚动淘汰旧帖（非空时至少保留最新 1 帖）。
fn trim_posts_window(posts: &mut Vec<Post>, max_posts: usize, max_bytes: usize) -> usize {
    if posts.is_empty() {
        return 0;
    }
    let sizes: Vec<usize> = posts.iter().map(post_json_bytes).collect();
    let mut kept_bytes = 0usize;
    let mut keep = 0usize;
    for &sz in sizes.iter().rev() {
        let next_bytes = kept_bytes.saturating_add(sz);
        if keep > 0 && (keep >= max_posts || next_bytes > max_bytes) {
            break;
        }
        kept_bytes = next_bytes;
        keep += 1;
    }
    let drop_count = posts.len().saturating_sub(keep);
    if drop_count > 0 {
        posts.drain(..drop_count);
    }
    kept_bytes
}

/// 滚动淘汰超出上限的旧帖后，推进落后成员的已读游标并重算未读数，保持游标与窗口严格自洽。
fn reconcile_cursors_for_base(state: &mut State, posts: &[Post]) {
    let first_seq = posts
        .first()
        .map_or(state.view.summary.head.saturating_add(1), |p| p.message.seq);
    let floor_processed = first_seq.saturating_sub(1);
    for set in state.ahead.values_mut() {
        set.retain(|&seq| seq >= first_seq);
    }
    state.ahead.retain(|_, set| !set.is_empty());
    for m in &mut state.view.members {
        if m.processed < floor_processed {
            m.processed = floor_processed;
            let mut ahead = state.ahead.get_mut(&m.name);
            let mut unread = 0u64;
            let mut contiguous = true;
            for post in posts {
                let seq = post.message.seq;
                if !post.incoming(&m.name) {
                    if contiguous {
                        m.processed = seq;
                    }
                    continue;
                }
                let already_read = ahead.as_ref().is_some_and(|set| set.contains(&seq));
                if already_read {
                    if contiguous {
                        if let Some(set) = ahead.as_deref_mut() {
                            set.remove(&seq);
                        }
                        m.processed = seq;
                    }
                } else {
                    contiguous = false;
                    unread += 1;
                }
            }
            m.unread = unread;
        }
    }
    state.ahead.retain(|_, set| !set.is_empty());
}

/// 压缩已淘汰（`killed`）成员的冗长简报，并在滚转时按上限裁剪不再被窗口帖子引用的最旧历史成员。
fn compact_killed_members(state: &mut State, retained_posts: &[Post], prune_excess: bool) {
    for m in &mut state.view.members {
        if m.status == SwarmStatus::Killed && m.brief.chars().count() > KILLED_BRIEF_MAX_CHARS {
            m.brief = truncate_clean(&m.brief, KILLED_BRIEF_MAX_CHARS);
        }
    }
    if !prune_excess {
        return;
    }
    let killed_count = state
        .view
        .members
        .iter()
        .filter(|m| m.status == SwarmStatus::Killed)
        .count();
    if killed_count <= MAX_KILLED_MEMBERS {
        return;
    }
    let referenced: HashSet<&str> = retained_posts
        .iter()
        .map(|p| p.message.author.as_str())
        .collect();
    let mut to_drop = killed_count - MAX_KILLED_MEMBERS;
    let mut dropped_names = HashSet::new();
    state.view.members.retain(|m| {
        if to_drop > 0 && m.status == SwarmStatus::Killed && !referenced.contains(m.name.as_str()) {
            to_drop -= 1;
            dropped_names.insert(m.name.clone());
            false
        } else {
            true
        }
    });
    if !dropped_names.is_empty() {
        state
            .overrides
            .retain(|name, _| !dropped_names.contains(name));
        state.mail.retain(|name, _| !dropped_names.contains(name));
        state
            .delivering
            .retain(|name, _| !dropped_names.contains(name));
        state.ahead.retain(|name, _| !dropped_names.contains(name));
    }
}

fn write_atomic_bytes(target: &Path, bytes: &[u8], sync: bool) -> Result<(), CoreError> {
    let dir = target.parent().expect("蜂群附属目录");
    std::fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    if sync {
        temp.as_file().sync_data()?;
    }
    temp.persist(target).map_err(|e| CoreError::Io(e.error))?;
    Ok(())
}

fn write_zstd_json<T: Serialize>(target: &Path, value: &T) -> Result<(), CoreError> {
    let raw = serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?;
    let compressed = zstd::stream::encode_all(raw.as_slice(), ZSTD_LEVEL)?;
    write_atomic_bytes(target, &compressed, true)
}

fn read_zstd_json<T: serde::de::DeserializeOwned>(target: &Path) -> Result<T, CoreError> {
    let file = File::open(target)?;
    let raw = zstd::stream::decode_all(file)?;
    serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))
}

fn read_bytes(file: &mut File, start: u64, end: u64) -> Result<Vec<u8>, CoreError> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end.checked_sub(start).ok_or_else(stale)?)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read<T: serde::de::DeserializeOwned>(
    file: &mut File,
    start: u64,
    end: u64,
) -> Result<T, CoreError> {
    let bytes = read_bytes(file, start, end)?;
    serde_json::from_slice(&bytes).map_err(|e| invalid(e.to_string()))
}

fn read_state(file: &mut File, start: u64, end: u64) -> Result<State, CoreError> {
    let bytes = read_bytes(file, start, end)?;
    parse_state(&bytes)
}

/// 解析状态快照；历史日志中若含已移除的 `"narrator"` 成员，则在内存中平滑过滤，不阻断历史查看。
pub(super) fn parse_state(bytes: &[u8]) -> Result<State, CoreError> {
    if let Ok(state) = serde_json::from_slice::<State>(bytes) {
        return Ok(state);
    }
    let mut raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
    let mut removed = Vec::new();
    if let Some(view) = raw
        .get_mut("view")
        .and_then(serde_json::Value::as_object_mut)
    {
        if let Some(members) = view
            .get_mut("members")
            .and_then(serde_json::Value::as_array_mut)
        {
            members.retain(|m| {
                let is_narrator =
                    m.get("kind").and_then(serde_json::Value::as_str) == Some("narrator");
                if is_narrator && let Some(name) = m.get("name").and_then(serde_json::Value::as_str)
                {
                    removed.push(name.to_owned());
                }
                !is_narrator
            });
        }
        if let Some(models) = view
            .get_mut("models")
            .and_then(serde_json::Value::as_object_mut)
        {
            models.remove("narrator");
        }
    }
    if !removed.is_empty()
        && let Some(root) = raw.as_object_mut()
    {
        for map_key in ["overrides", "mail", "delivering", "ahead"] {
            if let Some(map) = root
                .get_mut(map_key)
                .and_then(serde_json::Value::as_object_mut)
            {
                for name in &removed {
                    map.remove(name);
                }
            }
        }
    }
    serde_json::from_value(raw).map_err(|e| invalid(e.to_string()))
}

/// 直到根日志引用成员之前，子会话属于创建事务。失败、取消和部分创建都不能遗留孤儿。
pub(super) struct StagedSessions {
    inner: Arc<CoreInner>,
    pub ids: Vec<String>,
}

impl Drop for StagedSessions {
    fn drop(&mut self) {
        if self.ids.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.ids);
        let inner = self.inner.clone();
        moc_shared::task::spawn(async move {
            for id in ids {
                if let Err(error) = inner.sessions.delete(&id).await {
                    tracing::warn!(%id, %error, "回收未提交的蜂群成员失败");
                }
            }
        });
    }
}

/// 工作副本不含历史帖。失败直接丢弃，读者只看到上一次已提交的状态。
pub(super) struct Tx {
    pub inner: Arc<CoreInner>,
    pub root: String,
    pub record: Arc<SessionRecord>,
    pub store: OwnedMutexGuard<Store>,
    pub state: State,
    pub posts: Vec<Post>,
    pub call: Option<String>,
    pub staged: StagedSessions,
    /// 只有恢复意图成功持久化后才重新布防、解除相关供应商熔断。
    pub recovery: Option<ClientCapabilitySnapshot>,
    pub recovered_scopes: HashSet<crate::concurrency::RateKey>,
    pub recovery_origin: crate::service::operation::Recovery,
    pub recovered_ids: Vec<String>,
    fresh: bool,
}

impl Tx {
    pub async fn open(inner: &Arc<CoreInner>, root: &str) -> Result<Self, CoreError> {
        Self::lock(inner, root, None).await
    }

    pub async fn lock(
        inner: &Arc<CoreInner>,
        root: &str,
        initial: Option<State>,
    ) -> Result<Self, CoreError> {
        let runtime = inner.runtime(root).await;
        let mut store = runtime
            .swarm
            .get_or_init(Default::default)
            .clone()
            .lock_owned()
            .await;
        let record = inner.sessions.get(root).await?;
        let marker = record.state.lock().await.swarm.as_deref().cloned();
        if store.commit != marker {
            *store = if let Some(commit) = marker {
                let record = Arc::clone(&record);
                moc_shared::task::spawn_blocking(move || Store::load(&record, commit))
                    .await
                    .map_err(|e| invalid(e.to_string()))??
            } else {
                Store::default()
            };
            if let Some(state) = store.data.as_mut() {
                state.filter_retired(&inner.config().home)?;
            }
        }
        let fresh = initial.is_some();
        if fresh
            && (store.preparing
                || !store.frozen.is_empty()
                || store.data.as_ref().is_some_and(|s| {
                    s.workspaces
                        .values()
                        .any(|t| t.stage == super::workspace::Stage::Closing)
                }))
        {
            return Err(invalid(
                "Previous workspace cleanup is still running. Retry after it finishes.",
            ));
        }
        if fresh
            && store
                .data
                .as_ref()
                .is_some_and(|s| s.view.summary.phase != SwarmPhase::Off)
        {
            return Err(stale());
        }
        let state = initial.or_else(|| store.data.clone()).ok_or_else(stale)?;
        let staged = StagedSessions {
            inner: inner.clone(),
            ids: Vec::new(),
        };
        Ok(Self {
            inner: inner.clone(),
            root: root.into(),
            record,
            store,
            state,
            posts: Vec::new(),
            call: None,
            staged,
            recovery: None,
            recovered_scopes: HashSet::new(),
            recovery_origin: Default::default(),
            recovered_ids: Vec::new(),
            fresh,
        })
    }

    pub fn duplicate(&mut self, key: String) -> bool {
        if self.store.calls.contains(&key) {
            return true;
        }
        self.call = Some(key);
        false
    }

    pub fn arm(&mut self, caps: ClientCapabilitySnapshot) {
        self.store.live = Some(caps);
    }

    /// 延续会话追加事务的取消语义：从写附属帧到提交和发布都由同一任务持锁。
    pub async fn commit(self) -> Result<(), CoreError> {
        moc_shared::task::spawn_result(self.persist())
            .await
            .map_err(|e| invalid(e.to_string()))?
    }

    async fn persist(mut self) -> Result<(), CoreError> {
        let previous = self.store.commit.as_ref().map(|c| c.position);
        self.inner
            .sessions
            .ensure_write_lease(&self.root, &self.record, "moc-core")
            .await?;
        self.state.refresh_pulse();
        self.state.recompute_warnings();
        let summary = &mut self.state.view.summary;
        // 旧界面上确认的批量操作不能恢复确认后才中断的其它工作。
        if let Some(old) = self.store.commit.as_ref().map(|c| &c.summary)
            && old.swarm_id == summary.swarm_id
            && old.version == summary.version
            && old.pulse.interrupted != summary.pulse.interrupted
        {
            summary.version += 1;
        }
        summary.revision += 1;
        self.state.seal_tasks();
        compact_killed_members(&mut self.state, &[], false);
        let summary = self.state.view.summary.clone();
        let file_path = path(&self.record, &summary)?;
        let state_path = state_slot_path(&self.record, &summary, summary.revision)?;

        let new_posts_bytes = total_posts_bytes(&self.posts);
        let prev_base_gen = if self.fresh {
            0
        } else {
            self.store.base_generation
        };
        let prev_last_delta = if self.fresh {
            None
        } else {
            self.store.last_delta
        };
        let from_legacy = !self.fresh && previous.is_some_and(|p| p.end > p.snapshot);
        let log_len = if self.fresh {
            0
        } else {
            std::fs::metadata(&file_path).map_or(0, |m| m.len())
        };
        let next_posts_len = if self.fresh {
            self.posts.len()
        } else {
            self.store.posts.len() + self.posts.len()
        };
        let next_posts_bytes = if self.fresh {
            new_posts_bytes
        } else {
            self.store.posts_bytes.saturating_add(new_posts_bytes)
        };
        let next_calls_len = if self.fresh {
            usize::from(self.call.is_some())
        } else {
            self.store.call_order.len() + usize::from(self.call.is_some())
        };
        let should_roll = !self.fresh
            && (from_legacy
                || log_len >= ROLL_LOG_BYTES
                || next_posts_len > MAX_RETAINED_POSTS + ROLL_POSTS_HYSTERESIS
                || next_posts_bytes > MAX_RETAINED_POST_BYTES + ROLL_BYTES_HYSTERESIS
                || next_calls_len > MAX_RETAINED_CALLS + ROLL_CALLS_HYSTERESIS);

        struct RollResult {
            generation: u64,
            posts: Vec<Post>,
            posts_bytes: usize,
            calls: Vec<String>,
            old_base_path: Option<PathBuf>,
        }

        let (position, next_last_delta, delta, state, rolled) = if should_roll {
            let mut rolled_posts = self.store.posts.clone();
            rolled_posts.extend(self.posts);
            let rolled_posts_bytes = trim_posts_window(
                &mut rolled_posts,
                MAX_RETAINED_POSTS,
                MAX_RETAINED_POST_BYTES,
            );
            reconcile_cursors_for_base(&mut self.state, &rolled_posts);
            compact_killed_members(&mut self.state, &rolled_posts, true);

            let mut call_order = self.store.call_order.clone();
            if let Some(call) = self.call
                && !self.store.calls.contains(&call)
            {
                call_order.push_back(call);
            }
            while call_order.len() > MAX_RETAINED_CALLS {
                call_order.pop_front();
            }
            let rolled_calls: Vec<String> = call_order.into_iter().collect();

            let next_gen = prev_base_gen.saturating_add(1);
            let next_base_path = base_slot_path(&self.record, &summary, next_gen)?;
            let old_base_path = (prev_base_gen > 0)
                .then(|| base_slot_path(&self.record, &summary, prev_base_gen))
                .transpose()?;
            let pos = Position {
                start: 0,
                snapshot: 0,
                end: 0,
            };
            let state = self.state;
            let (base_posts, base_calls, state) =
                moc_shared::task::spawn_blocking(move || -> Result<_, CoreError> {
                    let base = BaseCheckpoint {
                        generation: next_gen,
                        head: summary.head,
                        posts: rolled_posts,
                        calls: rolled_calls,
                    };
                    write_zstd_json(&next_base_path, &base)?;
                    let checkpoint = StateCheckpoint {
                        position: pos,
                        last_delta: None,
                        base_generation: next_gen,
                        state,
                    };
                    write_zstd_json(&state_path, &checkpoint)?;
                    Ok((base.posts, base.calls, checkpoint.state))
                })
                .await
                .map_err(|e| invalid(e.to_string()))??;
            (
                pos,
                None,
                None,
                state,
                Some(RollResult {
                    generation: next_gen,
                    posts: base_posts,
                    posts_bytes: rolled_posts_bytes,
                    calls: base_calls,
                    old_base_path,
                }),
            )
        } else {
            let has_delta = !self.posts.is_empty() || self.call.is_some();
            let delta = Delta {
                parent: prev_last_delta,
                posts: self.posts,
                call: self.call,
            };
            let state = self.state;
            let file_path_for_write = file_path.clone();
            let (position, next_last_delta, delta, state) =
                moc_shared::task::spawn_blocking(move || -> Result<_, CoreError> {
                    std::fs::create_dir_all(file_path_for_write.parent().expect("蜂群附属目录"))?;
                    let (pos, next_last_delta) = if has_delta {
                        // 本代际尚无有效 Delta 时先清空可能残留在磁盘的旧滚转前尾段，避免旧内容滞留。
                        let mut file = if prev_last_delta.is_none() {
                            OpenOptions::new()
                                .create(true)
                                .write(true)
                                .truncate(true)
                                .open(&file_path_for_write)?
                        } else {
                            OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&file_path_for_write)?
                        };
                        let start = file.metadata()?.len();
                        let mut buf =
                            serde_json::to_vec(&delta).map_err(|e| invalid(e.to_string()))?;
                        buf.push(b'\n');
                        file.write_all(&buf)?;
                        file.sync_data()?;
                        let end = start + buf.len() as u64;
                        let pos = Position {
                            start,
                            snapshot: end,
                            end,
                        };
                        (pos, Some(pos))
                    } else {
                        let cursor = prev_last_delta.map_or(0, |p| p.snapshot);
                        (
                            Position {
                                start: cursor,
                                snapshot: cursor,
                                end: cursor,
                            },
                            prev_last_delta,
                        )
                    };
                    let checkpoint = StateCheckpoint {
                        position: pos,
                        last_delta: next_last_delta,
                        base_generation: prev_base_gen,
                        state,
                    };
                    write_zstd_json(&state_path, &checkpoint)?;
                    Ok((pos, next_last_delta, delta, checkpoint.state))
                })
                .await
                .map_err(|e| invalid(e.to_string()))??;
            (position, next_last_delta, Some(delta), state, None)
        };
        let commit = Commit {
            summary: summary.clone(),
            position,
            previous,
            sessions: state
                .view
                .members
                .iter()
                .filter_map(|m| m.session_id.clone())
                .collect(),
        };
        self.inner
            .sessions
            .append(
                &self.root,
                EntryPayload::SwarmCommit {
                    commit: Box::new(commit.clone()),
                },
            )
            .await?;
        let attached = std::mem::take(&mut self.staged.ids);
        self.staged.ids.extend(
            attached
                .iter()
                .filter(|id| !commit.sessions.contains(id))
                .cloned(),
        );
        for m in &state.view.members {
            let (Some(name), Some(id)) = (&m.workspace, &m.session_id) else {
                continue;
            };
            if attached.contains(id)
                && let Some(t) = state.workspaces.get(name)
                && t.ready()
                && let Err(error) =
                    crate::worktree::swarm::activate(&self.inner.config().home, &t.binding, id)
                        .await
            {
                tracing::warn!(%id, %error, "蜂群成员已提交，调度时重新核对工作树绑定");
            }
        }
        if let Some(roll) = rolled {
            // 根会话提交已写入磁盘，此时安全回收已被滚动基线取代的旧 `.jsonl` 与上一代基线文件。
            let old_base_path = roll.old_base_path;
            let _ = moc_shared::task::spawn_blocking(move || {
                let _ = write_atomic_bytes(&file_path, b"", false);
                if let Some(old) = old_base_path {
                    let _ = std::fs::remove_file(old);
                }
            })
            .await;
            self.store.posts = roll.posts;
            self.store.posts_bytes = roll.posts_bytes;
            self.store.calls.clear();
            self.store.call_order.clear();
            for call in roll.calls {
                self.store.record_call(call);
            }
            self.store.base_generation = roll.generation;
            self.store.last_delta = None;
        } else {
            if self.fresh {
                self.store.reset_history();
                // 启动轮已在锁内登记为协调者；只清掉上一个群的成员预留。
                self.store.running.retain(|id| id == &self.root);
                self.store.recovering.clear();
            }
            if let Some(delta) = delta {
                self.store.posts_bytes = self
                    .store
                    .posts_bytes
                    .saturating_add(total_posts_bytes(&delta.posts));
                self.store.posts.extend(delta.posts);
                if let Some(call) = delta.call {
                    self.store.record_call(call);
                }
            }
            self.store.last_delta = next_last_delta;
        }
        let resumed = self.recovery.is_some();
        if let Some(caps) = self.recovery {
            self.store.submitted_by = None;
            self.store.live = Some(caps);
            for id in self.recovered_ids {
                self.store.recovering.remove(&id);
                self.inner.supervisor.remove(&id);
            }
            for key in self.recovered_scopes {
                self.recovery_origin.authorize(&self.inner, &key, true);
            }
        }
        if summary.phase == SwarmPhase::Off || summary.paused {
            self.store.disarm();
        } else if !state.monitor_enabled()
            && let Some(timer) = self.store.timer.take()
        {
            timer.cancel();
        }
        let dispatch =
            self.store.live.is_some() && (resumed || !state.mail.is_empty()) && !summary.paused;
        let trees = !self.store.preparing
            && state.workspaces.values().any(|t| {
                matches!(
                    t.stage,
                    super::workspace::Stage::Queued | super::workspace::Stage::Closing
                )
            });
        self.store.data = Some(state);
        for id in &commit.sessions {
            self.inner.publish_session_update(
                id,
                None,
                SessionUpdate::SwarmChanged {
                    summary: summary.clone(),
                },
            );
        }
        self.store.commit = Some(commit);
        drop(self.store);
        if trees {
            super::workspace::wake(&self.inner, &self.root, &summary.swarm_id);
        }
        if dispatch {
            super::scheduler::kick(&self.inner, &self.root, &summary.swarm_id);
        }
        Ok(())
    }
}

/// 冷扫描兼容旧版日志（`SwarmPulse.workers` 缺失时）读取状态槽统计活跃非辅助工蜂数。
pub(crate) fn cold_active_workers(sidecar: &Path, swarm_id: &str, revision: u64) -> Option<usize> {
    if uuid::Uuid::parse_str(swarm_id).is_err() {
        return None;
    }
    #[derive(Deserialize)]
    struct MinimalCheckpoint {
        state: MinimalState,
    }
    #[derive(Deserialize)]
    struct MinimalState {
        view: MinimalView,
    }
    #[derive(Deserialize)]
    struct MinimalView {
        members: Vec<MinimalMember>,
    }
    #[derive(Deserialize)]
    struct MinimalMember {
        #[serde(default)]
        kind: Option<moc_protocol::methods::SwarmKind>,
        status: SwarmStatus,
    }
    let state_file = sidecar
        .join("swarm")
        .join(format!("{swarm_id}.state.{}.zst", revision & 1));
    let checkpoint: MinimalCheckpoint = read_zstd_json(&state_file).ok()?;
    let workers = checkpoint
        .state
        .view
        .members
        .iter()
        .filter(|m| m.status != SwarmStatus::Killed && m.kind.is_some_and(|k| !k.auxiliary()))
        .count();
    Some(workers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_runtime_alive_protects_armed_or_active_swarm_and_allows_idle_eviction() {
        let mut store = Store::default();
        assert!(!store.keeps_runtime_alive());

        // 仅布防（尚未写入内存态）或处于 Planning / Running 阶段时必须保留运行时。
        store.live = Some(ClientCapabilitySnapshot::default());
        assert!(store.keeps_runtime_alive());

        let mut state = State::new("root", "goal".into(), "demo/m:off".into(), 4);
        state.view.summary.phase = SwarmPhase::Planning;
        store.data = Some(state);
        assert!(store.keeps_runtime_alive());

        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Running;
        assert!(store.keeps_runtime_alive());

        // Pending 仅在待自动审批（submitted_by）时保护；普通静待用户审批可安全回收。
        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Pending;
        assert!(!store.keeps_runtime_alive());
        store.submitted_by = Some("op_1".into());
        assert!(store.keeps_runtime_alive());
        store.submitted_by = None;

        // Complete 若仍有待投递邮箱（如协调者最终汇报）则保护，清空后允许回收避免长期常驻。
        store.data.as_mut().unwrap().view.summary.phase = SwarmPhase::Complete;
        assert!(!store.keeps_runtime_alive());
        store
            .data
            .as_mut()
            .unwrap()
            .mail
            .insert("coordinator".into(), Delivery::Board);
        assert!(store.keeps_runtime_alive());
        store.data.as_mut().unwrap().mail.clear();
        assert!(!store.keeps_runtime_alive());

        // 即使已解除布防，只要还有在途成员、阻塞等待者或监控计时器仍必须保护。
        store.disarm();
        assert!(!store.keeps_runtime_alive());

        store.running.insert("worker_1".into());
        assert!(store.keeps_runtime_alive());
        store.running.clear();

        store.blocked.insert("worker_1".into());
        assert!(store.keeps_runtime_alive());
        store.blocked.clear();

        store.timer = Some(CancellationToken::new());
        assert!(store.keeps_runtime_alive());
        store.disarm();
        assert!(!store.keeps_runtime_alive());
    }

    fn make_post(seq: u64, author: &str, text: &str) -> Post {
        Post {
            message: moc_protocol::methods::SwarmMessage {
                seq,
                author: author.into(),
                channel: "general".into(),
                text: text.into(),
                screenshot: None,
                recipients: Vec::new(),
                broadcast: true,
                at_ms: seq * 1000,
                control: false,
                brief: false,
            },
            visible: vec![super::super::COORDINATOR.into(), "w1".into()],
        }
    }

    #[test]
    fn rolling_window_helpers_and_cursor_reconcile_handle_base_seq_gt_one() {
        let mut posts: Vec<Post> = (1..=400)
            .map(|seq| make_post(seq, "coordinator", &"x".repeat(4000)))
            .collect();
        let kept_bytes = trim_posts_window(&mut posts, MAX_RETAINED_POSTS, MAX_RETAINED_POST_BYTES);
        assert!(posts.len() <= MAX_RETAINED_POSTS);
        assert!(kept_bytes <= MAX_RETAINED_POST_BYTES);
        let first_seq = posts[0].message.seq;
        assert!(first_seq > 1);
        assert_eq!(posts.last().unwrap().message.seq, 400);

        let mut store = Store::default();
        store.posts = posts;
        assert!(store.post_by_seq(1).is_none());
        assert!(store.post_by_seq(first_seq - 1).is_none());
        assert_eq!(store.post_by_seq(first_seq).unwrap().message.seq, first_seq);
        assert_eq!(store.post_by_seq(400).unwrap().message.seq, 400);
        assert_eq!(store.posts_after(0).len(), store.posts.len());
        assert_eq!(store.posts_after(399).len(), 1);
        assert_eq!(store.posts_after(400).len(), 0);
        assert_eq!(store.posts_range(1, first_seq - 1).len(), 0);
        assert_eq!(store.posts_range(first_seq, first_seq + 2).len(), 3);

        let mut state = State::new("root", "goal".into(), "demo/m:off".into(), 4);
        state.view.summary.head = 400;
        let mut worker = state.view.members[0].clone();
        worker.name = "w1".into();
        worker.processed = 5;
        worker.unread = 395;
        state.view.members.push(worker);
        state
            .ahead
            .insert("w1".into(), BTreeSet::from([6, first_seq]));
        reconcile_cursors_for_base(&mut state, &store.posts);
        let w1 = state.member("w1").unwrap();
        // first_seq 已在 ahead 中，应连续推进到 first_seq 并重算剩余未读数。
        assert_eq!(w1.processed, first_seq);
        assert_eq!(w1.unread, (400 - first_seq));
        assert!(!state.ahead.contains_key("w1"));
    }

    #[test]
    fn compact_killed_members_trims_briefs_and_caps_unreferenced_history() {
        let mut state = State::new("root", "goal".into(), "demo/m:off".into(), 4);
        let template = state.view.members[0].clone();
        let long_brief = "很长的历史任务说明".repeat(80);
        for i in 0..(MAX_KILLED_MEMBERS + 20) {
            let mut m = template.clone();
            m.name = format!("old-{i}");
            m.status = SwarmStatus::Killed;
            m.brief = long_brief.clone();
            state.view.members.push(m);
        }
        let retained = vec![make_post(10, "old-0", "referenced")];
        compact_killed_members(&mut state, &retained, true);
        let killed: Vec<_> = state
            .view
            .members
            .iter()
            .filter(|m| m.status == SwarmStatus::Killed)
            .collect();
        assert_eq!(killed.len(), MAX_KILLED_MEMBERS);
        assert!(killed.iter().any(|m| m.name == "old-0"));
        assert!(
            killed
                .iter()
                .all(|m| m.brief.chars().count() <= KILLED_BRIEF_MAX_CHARS + 1)
        );
    }

    #[tokio::test]
    async fn rolling_journal_bounds_disk_size_and_migrates_legacy_format() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[providers.demo]\napi = \"openai_chat\"\nbase_url = \"http://127.0.0.1:1\"\napi_key = \"k\"\n[providers.demo.models.m]\ncontext_window = 128000\nmax_output_tokens = 4096\n",
        )
        .unwrap();
        let core = crate::Core::new_with_sandbox_support(
            crate::CoreConfig {
                home,
                cwd: work.clone(),
                session_dir: Some(tmp.path().join("sessions")),
                ..Default::default()
            },
            crate::sandbox::SandboxSupport::full_only(),
        )
        .unwrap();
        let inner = &core.inner;
        let root = inner
            .sessions
            .create(
                &work,
                "demo/m:off",
                moc_protocol::methods::SessionEngine::Standard,
                moc_protocol::methods::SessionPermission::Full,
                None,
                crate::session::entries::SessionOrigin::root(),
                false,
            )
            .await
            .unwrap()
            .id;
        let root_record = inner.sessions.get(&root).await.unwrap();
        inner
            .sessions
            .ensure_write_lease(&root, &root_record, "tui")
            .await
            .unwrap();

        // 1) 启动蜂群并连续写入足量帖子触发滚动压缩（~2.2 MiB 原始帖子）。
        let initial = State::new(&root, "goal".into(), "demo/m:off".into(), 4);
        let swarm_id = initial.view.summary.swarm_id.clone();
        let tx = Tx::lock(inner, &root, Some(initial)).await.unwrap();
        tx.commit().await.unwrap();

        let big_body = "a".repeat(12 * 1024);
        for i in 0..190u64 {
            let mut tx = Tx::open(inner, &root).await.unwrap();
            tx.post(
                super::super::COORDINATOR,
                None,
                format!("#{i} {big_body}"),
                None,
                false,
            )
            .unwrap();
            tx.commit().await.unwrap();
        }
        // 再做 40 次无帖子纯状态翻转提交，验证 .jsonl 零增长。
        let record = inner.sessions.get(&root).await.unwrap();
        let swarm_folder = record.paths.sidecar.join("swarm");
        let jsonl_path = swarm_folder.join(format!("{swarm_id}.jsonl"));
        let jsonl_before = std::fs::metadata(&jsonl_path).map_or(0, |m| m.len());
        for _ in 0..40 {
            let mut tx = Tx::open(inner, &root).await.unwrap();
            tx.state.view.summary.version += 1;
            tx.commit().await.unwrap();
        }
        let jsonl_after = std::fs::metadata(&jsonl_path).map_or(0, |m| m.len());
        assert_eq!(
            jsonl_before, jsonl_after,
            "空 delta 状态提交不得向 .jsonl 追加字节"
        );

        let total_disk: u64 = std::fs::read_dir(&swarm_folder)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum();
        assert!(
            total_disk < 2 * 1024 * 1024,
            "滚动定界后蜂群全部磁盘文件应严格低于 2 MiB，实际为 {total_disk} 字节"
        );

        // 模拟冷重启从磁盘重载：验证状态与滚动窗口完整恢复。
        let rt = inner.runtime(&root).await;
        *rt.swarm.get().unwrap().lock().await = Store::default();
        let reopened = Tx::open(inner, &root).await.unwrap();
        assert_eq!(reopened.state.view.summary.head, 190);
        assert!(
            reopened.store.posts.len() < 190,
            "超字节上限旧帖应已滚动裁剪"
        );
        assert_eq!(reopened.store.posts.last().unwrap().message.seq, 190);
        assert!(reopened.store.post_by_seq(190).is_some());
        drop(reopened);

        // 2) 验证旧版单文件 Delta\nState\n 格式能无损读取并在下次提交时自动滚转收缩。
        let legacy_root = inner
            .sessions
            .create(
                &work,
                "demo/m:off",
                moc_protocol::methods::SessionEngine::Standard,
                moc_protocol::methods::SessionPermission::Full,
                None,
                crate::session::entries::SessionOrigin::root(),
                false,
            )
            .await
            .unwrap()
            .id;
        let legacy_record = inner.sessions.get(&legacy_root).await.unwrap();
        inner
            .sessions
            .ensure_write_lease(&legacy_root, &legacy_record, "tui")
            .await
            .unwrap();
        let mut legacy_state = State::new(&legacy_root, "legacy".into(), "demo/m:off".into(), 4);
        legacy_state.view.summary.revision = 1;
        legacy_state.view.summary.head = 1;
        let legacy_id = legacy_state.view.summary.swarm_id.clone();
        let legacy_dir = legacy_record.paths.sidecar.join("swarm");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_path = legacy_dir.join(format!("{legacy_id}.jsonl"));
        let mut raw = serde_json::to_vec(&Delta {
            parent: None,
            posts: vec![make_post(1, super::super::COORDINATOR, "legacy hello")],
            call: Some("legacy-call".into()),
        })
        .unwrap();
        raw.push(b'\n');
        let snap_offset = raw.len() as u64;
        serde_json::to_writer(&mut raw, &legacy_state).unwrap();
        raw.push(b'\n');
        let end_offset = raw.len() as u64;
        std::fs::write(&legacy_path, &raw).unwrap();
        inner
            .sessions
            .append(
                &legacy_root,
                EntryPayload::SwarmCommit {
                    commit: Box::new(Commit {
                        summary: legacy_state.view.summary.clone(),
                        position: Position {
                            start: 0,
                            snapshot: snap_offset,
                            end: end_offset,
                        },
                        previous: None,
                        sessions: vec![legacy_root.clone()],
                    }),
                },
            )
            .await
            .unwrap();
        let mut tx = Tx::open(inner, &legacy_root).await.unwrap();
        assert_eq!(tx.store.posts.len(), 1);
        assert!(tx.duplicate("legacy-call".into()));
        tx.commit().await.unwrap();
        assert_eq!(
            std::fs::metadata(&legacy_path).unwrap().len(),
            0,
            "旧版大文件在首次新提交滚转后应被原子清零回收"
        );
        let rt2 = inner.runtime(&legacy_root).await;
        *rt2.swarm.get().unwrap().lock().await = Store::default();
        let migrated = Tx::open(inner, &legacy_root).await.unwrap();
        assert_eq!(migrated.store.posts.len(), 1);
        assert_eq!(migrated.store.posts[0].message.text, "legacy hello");
        drop(migrated);

        core.shutdown().await;
    }
}
