//! `session/search` 的扫描与缓存实现：
//! - 按 `session/list` 的新→旧顺序（`updated_at_ms` 降序）扫描最多 `MAX_SCANNED_SESSIONS` 个会话；
//! - 以 transcript 路径为键、`SnapshotId` 为新鲜度校验，在内存中缓存提取出的
//!   user/assistant `Text` 块（原始文本与预折叠小写文本），受严格字节预算与 LRU 驱逐约束；
//! - 热命中直接复用 `memchr::memmem::Finder` 在内存中完成匹配；冷未命中通过有界
//!   `spawn_blocking` worker 并行填充缓存，并保持 `updated_at_ms` 降序与 `limit` 提前退出。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use moc_protocol::methods::{SessionInfo, SessionSearchHit, SessionSearchMatch};

use super::SessionTable;
use super::cache_budget::{search_entry_overhead_bytes, search_text_item_bytes};
use super::entries::{UserInput, is_plan_execution_text};
use super::log::{self, LineVisitor, Policy};
use crate::error::CoreError;
use crate::hashline::SnapshotId;

/// 单个会话返回的命中上限：取时间最新的几条。
const MATCHES_PER_SESSION: usize = 3;
/// 一次搜索最多扫描的会话数；更早的不扫，由 `truncated` 上报。
const MAX_SCANNED_SESSIONS: usize = 300;
/// 摘录在命中点前后各留的字符数。
const SNIPPET_RADIUS: usize = 60;
/// 冷扫描并行 worker 上限，避免高核机器创建过多阻塞任务。
const MAX_SEARCH_WORKERS: usize = 8;
/// 默认搜索语料缓存总字节预算（32 MiB）。
const DEFAULT_SEARCH_CACHE_BUDGET_BYTES: usize = 32 * 1024 * 1024;
/// 默认单个会话可缓存的最大语料字节数（4 MiB）；超出则回退到流式扫描，避免驱逐整个缓存。
const DEFAULT_SEARCH_CACHE_MAX_SESSION_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchRole {
    User,
    Assistant,
}

impl SearchRole {
    fn from_message(message: &SearchMessage, source: Option<UserInput>) -> Option<Self> {
        if matches!(source, Some(UserInput::PlanExecution(_)))
            || (source == Some(UserInput::Generated)
                && matches!(message.content.as_slice(), [TextPart(Some(text))] if is_plan_execution_text(text)))
        {
            return None;
        }
        match message.role {
            moc_llm::Role::User => Some(Self::User),
            moc_llm::Role::Assistant => Some(Self::Assistant),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug)]
struct SearchTextItem {
    entry_id: Box<str>,
    role: SearchRole,
    at_ms: u64,
    text: Box<str>,
    lowered: Box<str>,
}

#[derive(Debug)]
struct CachedTranscript {
    items: Vec<SearchTextItem>,
    bytes: usize,
}

struct CacheEntry {
    revision: SnapshotId,
    corpus: Arc<CachedTranscript>,
    bytes: usize,
    last_access: u64,
}

struct SearchCacheInner {
    entries: HashMap<PathBuf, CacheEntry>,
    lru: BTreeMap<u64, PathBuf>,
    total_bytes: usize,
    next_seq: u64,
    max_total_bytes: usize,
    max_session_bytes: usize,
}

/// 基于文件 `SnapshotId` 的有界内存搜索语料库缓存。
///
/// 内部使用短临界区同步锁，绝不跨越 `.await` 或磁盘 I/O 持有。
pub(super) struct SearchCache {
    inner: parking_lot::Mutex<SearchCacheInner>,
    #[cfg(test)]
    hits: AtomicUsize,
    #[cfg(test)]
    misses: AtomicUsize,
}

impl SearchCache {
    pub(super) fn new() -> Self {
        Self::with_limits(
            DEFAULT_SEARCH_CACHE_BUDGET_BYTES,
            DEFAULT_SEARCH_CACHE_MAX_SESSION_BYTES,
        )
    }

    pub(super) fn with_limits(max_total_bytes: usize, max_session_bytes: usize) -> Self {
        Self {
            inner: parking_lot::Mutex::new(SearchCacheInner {
                entries: HashMap::new(),
                lru: BTreeMap::new(),
                total_bytes: 0,
                next_seq: 0,
                max_total_bytes,
                max_session_bytes,
            }),
            #[cfg(test)]
            hits: AtomicUsize::new(0),
            #[cfg(test)]
            misses: AtomicUsize::new(0),
        }
    }

    fn limits(&self) -> (usize, usize) {
        let inner = self.inner.lock();
        (inner.max_total_bytes, inner.max_session_bytes)
    }

    fn get(&self, path: &Path, revision: SnapshotId) -> Option<Arc<CachedTranscript>> {
        let mut inner = self.inner.lock();
        let matched = inner
            .entries
            .get(path)
            .is_some_and(|entry| entry.revision == revision);
        if matched {
            let next_seq = inner.next_seq.wrapping_add(1);
            inner.next_seq = next_seq;
            let entry = inner.entries.get_mut(path).expect("已确认存在该缓存条目");
            let prev_seq = entry.last_access;
            entry.last_access = next_seq;
            let corpus = Arc::clone(&entry.corpus);
            let lru_key = inner
                .lru
                .remove(&prev_seq)
                .unwrap_or_else(|| path.to_path_buf());
            inner.lru.insert(next_seq, lru_key);
            #[cfg(test)]
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(corpus);
        }
        // 修订号已变化：立即淘汰陈旧条目，释放预算。
        if let Some(stale) = inner.entries.remove(path) {
            inner.lru.remove(&stale.last_access);
            inner.total_bytes = inner.total_bytes.saturating_sub(stale.bytes);
        }
        #[cfg(test)]
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn insert(&self, path: PathBuf, revision: SnapshotId, corpus: Arc<CachedTranscript>) {
        let entry_bytes = corpus.bytes.saturating_add(search_entry_overhead_bytes(
            &path,
            std::mem::size_of::<CacheEntry>(),
        ));
        let mut inner = self.inner.lock();

        if let Some(old) = inner.entries.remove(&path) {
            inner.lru.remove(&old.last_access);
            inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
        }

        if entry_bytes > inner.max_session_bytes || entry_bytes > inner.max_total_bytes {
            return;
        }

        while inner.total_bytes.saturating_add(entry_bytes) > inner.max_total_bytes {
            let Some((_, oldest_path)) = inner.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = inner.entries.remove(&oldest_path) {
                inner.total_bytes = inner.total_bytes.saturating_sub(evicted.bytes);
            }
        }

        let seq = inner.next_seq.wrapping_add(1);
        inner.next_seq = seq;
        inner.lru.insert(seq, path.clone());
        inner.entries.insert(
            path,
            CacheEntry {
                revision,
                corpus,
                bytes: entry_bytes,
                last_access: seq,
            },
        );
        inner.total_bytes = inner.total_bytes.saturating_add(entry_bytes);
        debug_assert!(inner.total_bytes <= inner.max_total_bytes);
        debug_assert_eq!(inner.entries.len(), inner.lru.len());
    }

    pub(super) fn evict(&self, path: &Path) {
        let mut inner = self.inner.lock();
        if let Some(old) = inner.entries.remove(path) {
            inner.lru.remove(&old.last_access);
            inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
        }
    }

    pub(super) fn evict_under(&self, dir: &Path) {
        let mut inner = self.inner.lock();
        let keys: Vec<PathBuf> = inner
            .entries
            .keys()
            .filter(|path| path.starts_with(dir))
            .cloned()
            .collect();
        for key in keys {
            if let Some(old) = inner.entries.remove(&key) {
                inner.lru.remove(&old.last_access);
                inner.total_bytes = inner.total_bytes.saturating_sub(old.bytes);
            }
        }
    }

    pub(super) fn clear(&self) {
        let mut inner = self.inner.lock();
        inner.entries.clear();
        inner.lru.clear();
        inner.total_bytes = 0;
    }

    #[cfg(test)]
    pub(super) fn set_limits(&self, max_total_bytes: usize, max_session_bytes: usize) {
        let mut inner = self.inner.lock();
        inner.max_total_bytes = max_total_bytes;
        inner.max_session_bytes = max_session_bytes;
        while inner.total_bytes > inner.max_total_bytes {
            let Some((_, oldest_path)) = inner.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = inner.entries.remove(&oldest_path) {
                inner.total_bytes = inner.total_bytes.saturating_sub(evicted.bytes);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }

    #[cfg(test)]
    pub(super) fn total_bytes(&self) -> usize {
        self.inner.lock().total_bytes
    }

    #[cfg(test)]
    pub(super) fn contains(&self, path: &Path) -> bool {
        self.inner.lock().entries.contains_key(path)
    }

    #[cfg(test)]
    pub(super) fn reset_counters(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn counters(&self) -> (usize, usize) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }
}

/// 每行解析的最小形状；tool、finish_reason 等其余字段不构造对象树。
#[derive(serde::Deserialize)]
struct SearchEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    at_ms: u64,
    #[serde(default)]
    message: Option<SearchMessage>,
    #[serde(default)]
    user_input: Option<UserInput>,
}

#[derive(serde::Deserialize)]
struct SearchMessage {
    role: moc_llm::Role,
    #[serde(default)]
    content: Vec<TextPart>,
}

/// 仅提取 `{"Text": "<string>"}` 块，其它内容块（如 ToolCall / ToolResult）零分配跳过。
struct TextPart(Option<String>);

struct OptionalString(Option<String>);

impl<'de> serde::Deserialize<'de> for OptionalString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OptionalString;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("optional string")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(OptionalString(Some(value.to_owned())))
            }

            fn visit_string<E: serde::de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(OptionalString(Some(value)))
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(OptionalString(None))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptionalString(None))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                while map
                    .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                    .is_some()
                {}
                Ok(OptionalString(None))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl<'de> serde::Deserialize<'de> for TextPart {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = TextPart;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("message content part")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut text = None;
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "Text" {
                        text = map.next_value::<OptionalString>()?.0;
                    } else {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(TextPart(text))
            }

            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(TextPart(None))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(TextPart(None))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

struct SearchCandidate {
    info: SessionInfo,
    path: Option<PathBuf>,
    has_more: bool,
}

struct WarmPrefixResult {
    consumed: usize,
    hits: Vec<(usize, Vec<SessionSearchMatch>)>,
}

impl SessionTable {
    /// 跨会话正文子串搜索；返回按 `session/list` 顺序（`updated_at_ms` 降序）
    /// 的命中与「命中达上限或更早会话超出扫描预算」标记。
    pub(crate) async fn search(
        &self,
        query: &str,
        cwd: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<SessionSearchHit>, bool), CoreError> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() || limit == 0 {
            return Ok((Vec::new(), false));
        }

        let all_sessions = self.list_unlocked().await?;
        let total_len = all_sessions.len();
        let mut candidates = Vec::with_capacity(total_len.min(MAX_SCANNED_SESSIONS));
        let mut exceeded_scan_budget = false;
        // 缓存命中同样需要持有权，覆盖整个扫描批次（最多 300 个候选）。
        let mut guards = Vec::new();

        for (idx, info) in all_sessions.into_iter().enumerate() {
            if info.id.starts_with(crate::ids::REVIEW_PREFIX) {
                continue;
            }
            if candidates.len() >= MAX_SCANNED_SESSIONS {
                exceeded_scan_budget = true;
                break;
            }
            if cwd.is_some_and(|cwd| info.cwd != cwd) {
                continue;
            }
            let Some(paths) = self.store.find(&info.id).await? else {
                continue;
            };
            if self.locking {
                match self.own(paths.lock_file(&info.id), "moc-search") {
                    Ok(guard) => guards.push(guard),
                    Err(error) if error.to_string().contains("SESSION_LOCKED") => continue,
                    Err(error) => return Err(error),
                }
            }
            let path = Some(paths.transcript);
            candidates.push(SearchCandidate {
                info,
                path,
                has_more: idx + 1 < total_len,
            });
        }

        if candidates.is_empty() {
            return Ok((Vec::new(), exceeded_scan_budget));
        }

        let cache = Arc::clone(self.store.search_cache());
        let (mut hits, truncated) =
            search_candidates(candidates, exceeded_scan_budget, needle, limit, cache).await?;

        drop(guards);
        self.populate_external_locks(&mut hits, |hit| &mut hit.session)
            .await?;
        Ok((hits, truncated))
    }
}

fn search_worker_count() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(1, MAX_SEARCH_WORKERS)
}

async fn search_candidates(
    candidates: Vec<SearchCandidate>,
    exceeded_scan_budget: bool,
    needle: String,
    limit: usize,
    cache: Arc<SearchCache>,
) -> Result<(Vec<SessionSearchHit>, bool), CoreError> {
    let workers = search_worker_count();
    let needle = Arc::new(needle);
    let mut candidates: Vec<Option<SearchCandidate>> = candidates.into_iter().map(Some).collect();
    let total = candidates.len();
    let mut next_idx = 0usize;
    let mut hits = Vec::with_capacity(limit.min(total));
    let mut truncated = false;
    let mut wave_size = (workers * 4).max(limit).min(MAX_SCANNED_SESSIONS);

    while next_idx < total && hits.len() < limit {
        // 先在单次 spawn_blocking 内连续消费热缓存前缀，避免全命中时拆出多次并发调度。
        let remaining_paths: Vec<Option<PathBuf>> = candidates[next_idx..]
            .iter()
            .map(|candidate| candidate.as_ref().and_then(|c| c.path.clone()))
            .collect();
        let remaining_limit = limit - hits.len();
        let cache_clone = Arc::clone(&cache);
        let needle_clone = Arc::clone(&needle);

        let prefix = moc_shared::task::spawn_blocking(move || {
            scan_warm_prefix(
                &remaining_paths,
                &needle_clone,
                remaining_limit,
                &cache_clone,
            )
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?;

        for (offset, matches) in prefix.hits {
            let candidate = candidates[next_idx + offset]
                .take()
                .expect("候选会话仅消费一次");
            hits.push(SessionSearchHit {
                session: candidate.info,
                matches,
            });
            if hits.len() >= limit {
                truncated = candidate.has_more;
                break;
            }
        }
        next_idx += prefix.consumed;
        if hits.len() >= limit || next_idx >= total {
            break;
        }

        // 遇到缓存未命中：按波次派发有界 spawn_blocking worker 并行解码并填充缓存。
        let wave_end = (next_idx + wave_size).min(total);
        let wave_paths: Arc<Vec<Option<PathBuf>>> = Arc::new(
            candidates[next_idx..wave_end]
                .iter()
                .map(|candidate| candidate.as_ref().and_then(|c| c.path.clone()))
                .collect(),
        );
        let wave_len = wave_paths.len();
        let worker_count = workers.min(wave_len).max(1);
        let cursor = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let wave_paths = Arc::clone(&wave_paths);
            let cursor = Arc::clone(&cursor);
            let cache = Arc::clone(&cache);
            let needle = Arc::clone(&needle);
            handles.push(moc_shared::task::spawn_blocking(move || {
                let finder = memchr::memmem::Finder::new(needle.as_bytes());
                let mut local = Vec::new();
                loop {
                    let idx = cursor.fetch_add(1, Ordering::Relaxed);
                    if idx >= wave_paths.len() {
                        break;
                    }
                    let matches = match &wave_paths[idx] {
                        Some(path) => scan_with_cache(path, &needle, &finder, &cache),
                        None => Vec::new(),
                    };
                    if !matches.is_empty() {
                        local.push((idx, matches));
                    }
                }
                local
            }));
        }

        let mut wave_matches: Vec<Option<Vec<SessionSearchMatch>>> = vec![None; wave_len];
        for handle in handles {
            let local = handle
                .await
                .map_err(|error| CoreError::Session(error.to_string()))?;
            for (idx, matches) in local {
                wave_matches[idx] = Some(matches);
            }
        }

        for (offset, matches) in wave_matches.into_iter().enumerate() {
            let Some(matches) = matches else {
                continue;
            };
            let candidate = candidates[next_idx + offset]
                .take()
                .expect("候选会话仅消费一次");
            hits.push(SessionSearchHit {
                session: candidate.info,
                matches,
            });
            if hits.len() >= limit {
                truncated = candidate.has_more;
                break;
            }
        }

        next_idx = wave_end;
        wave_size = wave_size.saturating_mul(2).min(MAX_SCANNED_SESSIONS);
    }

    if hits.len() < limit && exceeded_scan_budget {
        truncated = true;
    }

    Ok((hits, truncated))
}

/// 连续匹配前缀中的所有缓存命中；遇到第一个缓存未命中立即停下，交给并行波次处理。
fn scan_warm_prefix(
    paths: &[Option<PathBuf>],
    needle: &str,
    limit: usize,
    cache: &SearchCache,
) -> WarmPrefixResult {
    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    let mut hits = Vec::new();
    let mut consumed = 0usize;

    for (offset, path) in paths.iter().enumerate() {
        let Some(path) = path else {
            consumed = offset + 1;
            continue;
        };
        let Ok(metadata) = std::fs::metadata(path) else {
            consumed = offset + 1;
            continue;
        };
        let revision = SnapshotId::from_metadata(&metadata);
        let Some(corpus) = cache.get(path, revision) else {
            break;
        };
        let matches = match_corpus(&corpus, needle, &finder);
        consumed = offset + 1;
        if !matches.is_empty() {
            hits.push((offset, matches));
            if hits.len() >= limit {
                break;
            }
        }
    }

    WarmPrefixResult { consumed, hits }
}

/// 查缓存并匹配单个 transcript；未命中时单遍提取语料并在修订号稳定时写入缓存。
fn scan_with_cache(
    path: &Path,
    needle: &str,
    finder: &memchr::memmem::Finder<'_>,
    cache: &SearchCache,
) -> Vec<SessionSearchMatch> {
    let Ok(before_meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let before_rev = SnapshotId::from_metadata(&before_meta);
    if let Some(corpus) = cache.get(path, before_rev) {
        return match_corpus(&corpus, needle, finder);
    }

    let (max_total_bytes, max_session_bytes) = cache.limits();
    let cap = max_total_bytes.min(max_session_bytes);
    let overhead = search_entry_overhead_bytes(path, std::mem::size_of::<CacheEntry>());
    let max_corpus_bytes = cap.saturating_sub(overhead);

    let (matches, corpus) = extract_or_scan(path, needle, finder, max_corpus_bytes);
    if let Some(corpus) = corpus {
        // 仅在读取前后修订号一致时入缓存，避免把并发追加期间的半成品贴到旧修订号上。
        let stable = std::fs::metadata(path)
            .is_ok_and(|after_meta| SnapshotId::from_metadata(&after_meta) == before_rev);
        if stable {
            cache.insert(path.to_path_buf(), before_rev, corpus);
        }
    }
    matches
}

/// 逆序匹配已缓存的语料条目，拿到最新的 [`MATCHES_PER_SESSION`] 条命中即提前退出。
fn match_corpus(
    corpus: &CachedTranscript,
    needle: &str,
    finder: &memchr::memmem::Finder<'_>,
) -> Vec<SessionSearchMatch> {
    let mut matches = Vec::new();
    for item in corpus.items.iter().rev() {
        let Some((start, end)) = find_match_range(&item.text, &item.lowered, needle, finder) else {
            continue;
        };
        matches.push(SessionSearchMatch {
            entry_id: item.entry_id.to_string(),
            role: item.role.as_str().to_owned(),
            snippet: snippet(&item.text, start, end),
            at_ms: item.at_ms,
        });
        if matches.len() >= MATCHES_PER_SESSION {
            break;
        }
    }
    matches
}

fn find_match_range(
    text: &str,
    lowered: &str,
    needle: &str,
    finder: &memchr::memmem::Finder<'_>,
) -> Option<(usize, usize)> {
    let lowered_pos = finder.find(lowered.as_bytes())?;
    // 先精确字节查找以保持与串行实现一致的摘录定位；小写展开字节（如 'İ'）时由 snippet 按 char 边界收紧。
    if let Some(pos) = finder.find(text.as_bytes()) {
        Some((pos, pos + needle.len()))
    } else {
        let end = if lowered.len() == text.len() {
            lowered_pos + needle.len()
        } else {
            (lowered_pos + needle.len()).min(text.len())
        };
        Some((lowered_pos, end))
    }
}

enum ScanMode {
    Extract {
        committed: Vec<SearchTextItem>,
        pending: Vec<SearchTextItem>,
        committed_bytes: usize,
        pending_bytes: usize,
    },
    Stream {
        committed: Vec<SessionSearchMatch>,
        pending: Vec<SessionSearchMatch>,
    },
}

struct ExtractOrScan<'query> {
    needle: &'query str,
    finder: &'query memchr::memmem::Finder<'query>,
    prefilter: bool,
    max_corpus_bytes: usize,
    mode: ScanMode,
}

impl ExtractOrScan<'_> {
    fn transition_to_stream(&mut self) {
        let prev = std::mem::replace(
            &mut self.mode,
            ScanMode::Stream {
                committed: Vec::new(),
                pending: Vec::new(),
            },
        );
        if let ScanMode::Extract {
            committed, pending, ..
        } = prev
        {
            let mut committed_matches = Vec::new();
            for item in &committed {
                if let Some((start, end)) =
                    find_match_range(&item.text, &item.lowered, self.needle, self.finder)
                {
                    committed_matches.push(SessionSearchMatch {
                        entry_id: item.entry_id.to_string(),
                        role: item.role.as_str().to_owned(),
                        snippet: snippet(&item.text, start, end),
                        at_ms: item.at_ms,
                    });
                    keep_latest(&mut committed_matches);
                }
            }
            let mut pending_matches = Vec::new();
            for item in &pending {
                if let Some((start, end)) =
                    find_match_range(&item.text, &item.lowered, self.needle, self.finder)
                {
                    pending_matches.push(SessionSearchMatch {
                        entry_id: item.entry_id.to_string(),
                        role: item.role.as_str().to_owned(),
                        snippet: snippet(&item.text, start, end),
                        at_ms: item.at_ms,
                    });
                    keep_latest(&mut pending_matches);
                }
            }
            self.mode = ScanMode::Stream {
                committed: committed_matches,
                pending: pending_matches,
            };
        }
    }
}

impl LineVisitor for ExtractOrScan<'_> {
    fn line(&mut self, line: &[u8], _: log::LinePosition) -> Result<(), CoreError> {
        match &mut self.mode {
            ScanMode::Extract { .. } => {
                let Ok(entry) = serde_json::from_slice::<SearchEntry>(line) else {
                    return Ok(());
                };
                if entry.kind != "message" {
                    return Ok(());
                }
                let Some(message) = entry.message else {
                    return Ok(());
                };
                let Some(role) = SearchRole::from_message(&message, entry.user_input) else {
                    return Ok(());
                };

                let mut parts = message.content.into_iter();
                while let Some(TextPart(text)) = parts.next() {
                    let Some(text) = text else {
                        continue;
                    };
                    let lowered = text.to_lowercase();
                    let item_bytes = search_text_item_bytes(
                        &entry.id,
                        &text,
                        &lowered,
                        std::mem::size_of::<SearchTextItem>(),
                    );
                    let exceeds = match &self.mode {
                        ScanMode::Extract {
                            committed_bytes,
                            pending_bytes,
                            ..
                        } => {
                            committed_bytes
                                .saturating_add(*pending_bytes)
                                .saturating_add(item_bytes)
                                > self.max_corpus_bytes
                        }
                        ScanMode::Stream { .. } => true,
                    };
                    if exceeds {
                        self.transition_to_stream();
                        if let ScanMode::Stream { pending, .. } = &mut self.mode {
                            if let Some((start, end)) =
                                find_match_range(&text, &lowered, self.needle, self.finder)
                            {
                                pending.push(SessionSearchMatch {
                                    entry_id: entry.id.clone(),
                                    role: role.as_str().to_owned(),
                                    snippet: snippet(&text, start, end),
                                    at_ms: entry.at_ms,
                                });
                                keep_latest(pending);
                            }
                            for TextPart(rest_text) in parts {
                                let Some(rest_text) = rest_text else {
                                    continue;
                                };
                                let rest_lowered = rest_text.to_lowercase();
                                if let Some((start, end)) = find_match_range(
                                    &rest_text,
                                    &rest_lowered,
                                    self.needle,
                                    self.finder,
                                ) {
                                    pending.push(SessionSearchMatch {
                                        entry_id: entry.id.clone(),
                                        role: role.as_str().to_owned(),
                                        snippet: snippet(&rest_text, start, end),
                                        at_ms: entry.at_ms,
                                    });
                                    keep_latest(pending);
                                }
                            }
                        }
                        break;
                    }
                    if let ScanMode::Extract {
                        pending,
                        pending_bytes,
                        ..
                    } = &mut self.mode
                    {
                        pending.push(SearchTextItem {
                            entry_id: entry.id.clone().into_boxed_str(),
                            role,
                            at_ms: entry.at_ms,
                            text: text.into_boxed_str(),
                            lowered: lowered.into_boxed_str(),
                        });
                        *pending_bytes = pending_bytes.saturating_add(item_bytes);
                    }
                }
            }
            ScanMode::Stream { pending, .. } => {
                if !self.prefilter || raw_contains(line, self.needle, self.finder) {
                    collect_with_finder(line, self.needle, self.finder, pending);
                    keep_latest(pending);
                }
            }
        }
        Ok(())
    }

    fn finish_frame(&mut self, valid: bool) {
        match &mut self.mode {
            ScanMode::Extract {
                committed,
                pending,
                committed_bytes,
                pending_bytes,
            } => {
                if valid {
                    committed.append(pending);
                    *committed_bytes = committed_bytes.saturating_add(*pending_bytes);
                } else {
                    pending.clear();
                }
                *pending_bytes = 0;
            }
            ScanMode::Stream { committed, pending } => {
                if valid {
                    committed.append(pending);
                    keep_latest(committed);
                } else {
                    pending.clear();
                }
            }
        }
    }
}

/// 单遍读取 transcript：在单会话字节上限内提取完整语料供缓存复用；
/// 超出上限时原地释放语料缓冲并切换到直接流式匹配。
fn extract_or_scan(
    path: &Path,
    needle: &str,
    finder: &memchr::memmem::Finder<'_>,
    max_corpus_bytes: usize,
) -> (Vec<SessionSearchMatch>, Option<Arc<CachedTranscript>>) {
    let prefilter = !needle.chars().any(|c| c < ' ' || c == '"' || c == '\\');
    let base_bytes = std::mem::size_of::<CachedTranscript>();
    let mode = if max_corpus_bytes < base_bytes {
        ScanMode::Stream {
            committed: Vec::new(),
            pending: Vec::new(),
        }
    } else {
        ScanMode::Extract {
            committed: Vec::new(),
            pending: Vec::new(),
            committed_bytes: base_bytes,
            pending_bytes: 0,
        }
    };
    let mut visitor = ExtractOrScan {
        needle,
        finder,
        prefilter,
        max_corpus_bytes,
        mode,
    };
    let read_ok = match log::visit_lines(path, Policy::SkipFrame, &mut visitor) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "session/search 跳过无法完整读取的 transcript");
            false
        }
    };
    match visitor.mode {
        ScanMode::Extract {
            mut committed,
            committed_bytes,
            ..
        } => {
            committed.shrink_to_fit();
            let corpus = Arc::new(CachedTranscript {
                items: committed,
                bytes: committed_bytes,
            });
            let matches = match_corpus(&corpus, needle, finder);
            let cacheable = read_ok.then_some(corpus);
            (matches, cacheable)
        }
        ScanMode::Stream { mut committed, .. } => {
            committed.reverse();
            (committed, None)
        }
    }
}

/// 扫单个 transcript；坏文件或坏帧只丢命中不失败。扫描顺序即时间序，
/// 最后只留最新的 [`MATCHES_PER_SESSION`] 条并反转为新→旧。
#[cfg(test)]
fn scan(path: &Path, needle: &str) -> Vec<SessionSearchMatch> {
    // 预筛的前提：搜索词不含会被 JSON 转义的字符（引号、反斜杠、控制字符），
    // 否则命中行的原始字节里没有它的逐字字节，只能逐行解析。
    let prefilter = !needle.chars().any(|c| c < ' ' || c == '"' || c == '\\');
    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    let mut visitor = Search {
        needle,
        finder: &finder,
        prefilter,
        committed: Vec::new(),
        pending: Vec::new(),
    };
    if let Err(error) = log::visit_lines(path, Policy::SkipFrame, &mut visitor) {
        tracing::warn!(path = %path.display(), %error, "session/search 跳过无法完整读取的 transcript");
    }
    visitor.committed.reverse();
    visitor.committed
}

#[cfg(test)]
struct Search<'query> {
    needle: &'query str,
    finder: &'query memchr::memmem::Finder<'query>,
    prefilter: bool,
    committed: Vec<SessionSearchMatch>,
    pending: Vec<SessionSearchMatch>,
}

#[cfg(test)]
impl LineVisitor for Search<'_> {
    fn line(&mut self, line: &[u8], _: log::LinePosition) -> Result<(), CoreError> {
        if !self.prefilter || raw_contains(line, self.needle, self.finder) {
            collect_with_finder(line, self.needle, self.finder, &mut self.pending);
            keep_latest(&mut self.pending);
        }
        Ok(())
    }

    fn finish_frame(&mut self, valid: bool) {
        if valid {
            self.committed.append(&mut self.pending);
            keep_latest(&mut self.committed);
        } else {
            self.pending.clear();
        }
    }
}

fn keep_latest(matches: &mut Vec<SessionSearchMatch>) {
    if matches.len() > MATCHES_PER_SESSION {
        matches.drain(..matches.len() - MATCHES_PER_SESSION);
    }
}

/// 原始行的小写预筛：needle 已小写，两边一致折叠后命中行必然包含它。
fn raw_contains(line: &[u8], needle: &str, finder: &memchr::memmem::Finder<'_>) -> bool {
    if needle.is_ascii() {
        let lowered = line.to_ascii_lowercase();
        finder.find(&lowered).is_some()
    } else {
        let lowered = String::from_utf8_lossy(line).to_lowercase();
        finder.find(lowered.as_bytes()).is_some()
    }
}

/// 解析候选行，收集 user/assistant 消息顶层 `Text` 块的命中。
fn collect_with_finder(
    line: &[u8],
    needle: &str,
    finder: &memchr::memmem::Finder<'_>,
    matches: &mut Vec<SessionSearchMatch>,
) {
    let Ok(entry) = serde_json::from_slice::<SearchEntry>(line) else {
        return;
    };
    if entry.kind != "message" {
        return;
    }
    let Some(message) = entry.message else {
        return;
    };
    let Some(role) = SearchRole::from_message(&message, entry.user_input) else {
        return;
    };
    for TextPart(text) in message.content {
        let Some(text) = text else {
            continue;
        };
        let (start, end) = match finder.find(text.as_bytes()) {
            Some(pos) => (pos, pos + needle.len()),
            None => {
                let lowered = text.to_lowercase();
                let Some(pos) = finder.find(lowered.as_bytes()) else {
                    continue;
                };
                let end = if lowered.len() == text.len() {
                    pos + needle.len()
                } else {
                    (pos + needle.len()).min(text.len())
                };
                (pos, end)
            }
        };
        matches.push(SessionSearchMatch {
            entry_id: entry.id.clone(),
            role: role.as_str().to_owned(),
            snippet: snippet(&text, start, end),
            at_ms: entry.at_ms,
        });
    }
}

/// 命中区间前后各留 [`SNIPPET_RADIUS`] 个字符，空白折叠成单空格。
fn snippet(text: &str, start: usize, end: usize) -> String {
    let start = floor_char_boundary(text, start.min(text.len()));
    let end = ceil_char_boundary(text, end.min(text.len()).max(start));
    let from = text[..start]
        .char_indices()
        .rev()
        .nth(SNIPPET_RADIUS - 1)
        .map(|(index, _)| index)
        .unwrap_or(0);
    let to = text[end..]
        .char_indices()
        .nth(SNIPPET_RADIUS)
        .map(|(index, _)| end + index)
        .unwrap_or(text.len());
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    out.push_str(
        &text[from..to]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    if to < text.len() {
        out.push('…');
    }
    out
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::time::Instant;

    use moc_protocol::methods::{SessionEngine, SessionPermission};

    use super::*;
    use crate::session::entries::{Entry, EntryPayload, SessionOrigin};
    use crate::session::store::{SessionFile, SessionStore};

    fn line(ty: &str, role: &str, text: &str) -> String {
        format!(
            r#"{{"type":"{ty}","id":"e1","at_ms":7,"message":{{"role":"{role}","content":[{{"Text":{}}}]}}}}"#,
            serde_json::to_string(text).unwrap()
        )
    }

    fn write_transcript(dir: &Path, lines: &[String]) -> std::path::PathBuf {
        let path = dir.join("a.jsonl");
        let mut file = std::fs::File::create(&path).unwrap();
        for l in lines {
            writeln!(file, "{l}").unwrap();
        }
        path
    }

    async fn write_compressed_session(
        store: &SessionStore,
        cwd: &Path,
        id: &str,
        created_at_ms: u64,
        messages: &[(bool, &str)],
    ) -> (super::super::store::SessionPaths, SessionFile, String) {
        let paths = store.paths_for_compressed(cwd, id, created_at_ms);
        let header = Entry::header(
            id.into(),
            cwd.to_string_lossy().into_owned(),
            "p/model".into(),
            SessionEngine::Standard,
            SessionPermission::Full,
            SessionOrigin::root(),
            format!("会话 {id}"),
            created_at_ms,
        );
        let mut entries = Vec::with_capacity(messages.len() + 1);
        entries.push(header);
        let mut parent = entries[0].id().to_owned();
        for (idx, (is_user, body)) in messages.iter().enumerate() {
            let message = if *is_user {
                moc_llm::Message::user_text(*body)
            } else {
                moc_llm::Message::assistant_text(*body)
            };
            let entry = Entry::from_payload(
                EntryPayload::Message {
                    message,
                    tool: None,
                    finish_reason: None,
                    agent: None,
                    goal: None,
                },
                parent,
                created_at_ms + idx as u64 + 1,
            );
            parent = entry.id().to_owned();
            entries.push(entry);
        }
        let file = SessionFile::create_with_header(&paths.transcript, &entries[0])
            .await
            .expect("创建压缩会话文件");
        file.rewrite(&entries).await.expect("写入压缩会话条目");
        (paths, file, parent)
    }

    #[test]
    fn scan_只匹配user与assistant的text块() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_transcript(
            dir.path(),
            &[
                line("message", "User", "hello Foo world"),
                r#"{"type":"message","user_input":{"plan_execution":"plan_1"},"message":{"role":"User","content":[{"Text":"Foo"}]}}"#.to_owned(),
                line("message", "Tool", "Foo in tool"),
                line("message", "Assistant", "answer foo"),
                r#"{"type":"goal_change","id":"g1","at_ms":8}"#.to_owned(),
                "not json foo".to_owned(),
            ],
        );
        let matches = scan(&path, "foo");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].role, "assistant");
        assert_eq!(matches[1].role, "user");
        assert_eq!(matches[1].entry_id, "e1");
    }

    #[test]
    fn 预筛放行后仍需解析验证() {
        // 搜索词出现在非 Text 字段（如 tool 名），解析后不应命中。
        let dir = tempfile::tempdir().unwrap();
        let raw = r#"{"type":"message","id":"e2","at_ms":9,"message":{"role":"Assistant","content":[{"ToolCall":{"id":"c1","name":"foo_tool","arguments":{}}}]}}"#;
        let path = write_transcript(dir.path(), &[raw.to_owned()]);
        assert!(scan(&path, "foo").is_empty());
    }

    #[test]
    fn snippet_按字符留上下文并折叠空白() {
        let text = format!("{}foo{}", "a".repeat(100), "b".repeat(100));
        let out = snippet(&text, 100, 103);
        assert!(out.starts_with('…'));
        assert!(out.ends_with('…'));
        assert_eq!(out.matches('a').count(), SNIPPET_RADIUS);
        assert_eq!(out.matches('b').count(), SNIPPET_RADIUS);
        assert!(out.contains("foo"));
    }

    #[test]
    fn corrupt_multiline_frames_do_not_contribute_search_matches() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jsonl.zst");
        let first = format!("{}\n", line("message", "User", "prefix foo"));
        let bad = format!("{}\n", line("message", "Assistant", "corrupt foo")).repeat(256);
        let last = format!("{}\n", line("message", "Assistant", "suffix foo"));
        let mut bytes = log::compress_frame(first.as_bytes()).unwrap();
        let mut frame = log::compress_frame(bad.as_bytes()).unwrap();
        *frame.last_mut().unwrap() ^= 0xff;
        bytes.extend(frame);
        bytes.extend(log::compress_frame(last.as_bytes()).unwrap());
        std::fs::write(&path, bytes).unwrap();

        let matches = scan(&path, "foo");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].snippet, "suffix foo");
        assert_eq!(matches[1].snippet, "prefix foo");
    }

    #[tokio::test]
    async fn cold_and_warm_search_match_serial_for_escaped_non_ascii_and_corrupt_frames() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let cwd_a = Path::new("/tmp/search-parity-a");
        let cwd_b = Path::new("/tmp/search-parity-b");

        // 会话 1：包含 JSON 转义字符、非 ASCII（含小写字节展开的 'İ'）与多条命中。
        let (p1, _, _) = write_compressed_session(
            &store,
            cwd_a,
            "ses_parity_001",
            1_728_000_001_000,
            &[
                (true, "第一条含引号 \"quoted\\path\" 与换行\n内容"),
                (false, "Turkish İSTANBUL and 中文检索 ÜBER"),
                (true, "Foo first then foo second"),
                (false, "older match alpha"),
                (true, "middle match alpha"),
                (false, "newer match alpha"),
                (true, "latest match alpha"),
            ],
        )
        .await;

        // 会话 2：不同工作区 cwd_b，用于验证 cwd 过滤与 truncated 语义。
        let (p2, _, _) = write_compressed_session(
            &store,
            cwd_b,
            "ses_parity_002",
            1_728_000_002_000,
            &[(true, "other workspace alpha \"quoted\\path\"")],
        )
        .await;

        // 会话 3：包含损坏的 zstd 中间帧。
        let (p3, _, _) = write_compressed_session(
            &store,
            cwd_a,
            "ses_parity_003",
            1_728_000_003_000,
            &[(true, "prefix alpha")],
        )
        .await;
        {
            let mut bytes = std::fs::read(&p3.transcript).unwrap();
            let bad_line =
                format!("{}\n", line("message", "Assistant", "corrupt alpha")).repeat(128);
            let mut bad_frame = log::compress_frame(bad_line.as_bytes()).unwrap();
            *bad_frame.last_mut().unwrap() ^= 0xff;
            bytes.extend(bad_frame);
            let good_line = format!("{}\n", line("message", "Assistant", "suffix alpha"));
            bytes.extend(log::compress_frame(good_line.as_bytes()).unwrap());
            std::fs::write(&p3.transcript, bytes).unwrap();
        }

        let table = SessionTable::new(dir.path(), false);
        let queries = [
            ("\"quoted\\path\"", None, 10),
            ("istanbul", None, 10),
            ("über", None, 10),
            ("中文检索", None, 10),
            ("foo", None, 10),
            ("alpha", None, 10),
            ("alpha", Some("/tmp/search-parity-a"), 1),
            ("alpha", Some("/tmp/search-parity-a"), 2),
        ];

        let listed = table.list_unlocked().await.unwrap();
        let path_map: HashMap<String, PathBuf> = HashMap::from([
            ("ses_parity_001".into(), p1.transcript.clone()),
            ("ses_parity_002".into(), p2.transcript.clone()),
            ("ses_parity_003".into(), p3.transcript.clone()),
        ]);

        for (query, cwd, limit) in queries {
            // 串行参考实现
            let needle = query.trim().to_lowercase();
            let mut expected_hits = Vec::new();
            let mut expected_truncated = false;
            let mut scanned = 0usize;
            for info in &listed {
                if expected_hits.len() >= limit || scanned >= MAX_SCANNED_SESSIONS {
                    expected_truncated = true;
                    break;
                }
                if cwd.is_some_and(|c| info.cwd != c) {
                    continue;
                }
                scanned += 1;
                let matches = scan(&path_map[&info.id], &needle);
                if !matches.is_empty() {
                    expected_hits.push((info.id.clone(), matches));
                }
            }

            // 冷运行
            table.clear_history_views();
            let (cold_hits, cold_truncated) = table.search(query, cwd, limit).await.unwrap();
            let cold_pairs: Vec<_> = cold_hits
                .iter()
                .map(|h| (h.session.id.clone(), h.matches.clone()))
                .collect();
            assert_eq!(cold_pairs, expected_hits, "冷搜索结果不一致: query={query}");
            assert_eq!(
                cold_truncated, expected_truncated,
                "冷搜索 truncated 不一致: query={query}"
            );

            // 热运行：应全部命中缓存且结果完全一致
            table.store.search_cache().reset_counters();
            let (warm_hits, warm_truncated) = table.search(query, cwd, limit).await.unwrap();
            let warm_pairs: Vec<_> = warm_hits
                .iter()
                .map(|h| (h.session.id.clone(), h.matches.clone()))
                .collect();
            assert_eq!(warm_pairs, expected_hits, "热搜索结果不一致: query={query}");
            assert_eq!(
                warm_truncated, expected_truncated,
                "热搜索 truncated 不一致: query={query}"
            );
            let (hits_count, misses_count) = table.store.search_cache().counters();
            assert_eq!(misses_count, 0, "热搜索不应产生缓存未命中: query={query}");
            assert!(hits_count > 0, "热搜索应命中缓存: query={query}");
        }
    }

    #[tokio::test]
    async fn append_invalidates_snapshot_and_delete_or_clear_evicts_cache() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let cwd = Path::new("/tmp/search-invalidation");
        let (paths, file, parent) = write_compressed_session(
            &store,
            cwd,
            "ses_inv_001",
            1_728_000_000_000,
            &[(true, "initial_token_only")],
        )
        .await;

        let table = SessionTable::new(dir.path(), false);
        let (hits, _) = table.search("initial_token_only", None, 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(table.store.search_cache().contains(&paths.transcript));

        // 追加新消息后，SnapshotId 变化必须令缓存失效并返回新命中。
        let appended = Entry::from_payload(
            EntryPayload::Message {
                message: moc_llm::Message::assistant_text("brand_new_appended_token"),
                tool: None,
                finish_reason: None,
                agent: None,
                goal: None,
            },
            parent,
            1_728_000_000_100,
        );
        file.append(&appended, None).await.unwrap();

        let (hits, _) = table
            .search("brand_new_appended_token", None, 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].matches[0].role, "assistant");

        // clear_history_views 必须立即清空搜索缓存。
        table.clear_history_views();
        assert_eq!(table.store.search_cache().len(), 0);
        assert_eq!(table.store.search_cache().total_bytes(), 0);

        // 重新填充缓存后，SessionStore::delete 必须立即驱逐对应条目。
        let (hits, _) = table
            .search("brand_new_appended_token", None, 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert!(table.store.search_cache().contains(&paths.transcript));

        table
            .store
            .delete("ses_inv_001", &paths)
            .await
            .expect("删除会话");
        assert!(!table.store.search_cache().contains(&paths.transcript));
        assert_eq!(table.store.search_cache().total_bytes(), 0);
    }

    #[tokio::test]
    async fn lru_eviction_respects_budget_and_oversized_session_falls_back_to_stream() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let cwd = Path::new("/tmp/search-budget");

        let mut session_paths = Vec::new();
        for i in 0..6u64 {
            let body = format!("session_{i}_payload {}", "x".repeat(600));
            let (paths, _, _) = write_compressed_session(
                &store,
                cwd,
                &format!("ses_lru_{i:03}"),
                1_728_000_000_000 + i * 1000,
                &[(true, &body)],
            )
            .await;
            session_paths.push(paths.transcript);
        }

        // 设置总预算仅能容纳约 3 份会话，单会话上限 4 KiB。
        let budget = 5_000;
        let single_cap = 4_000;
        let table = SessionTable::new(dir.path(), false);
        table.store.search_cache().set_limits(budget, single_cap);

        let (hits, truncated) = table.search("session_0_payload", None, 10).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!truncated);
        assert!(
            table.store.search_cache().total_bytes() <= budget,
            "总缓存字节 {} 不得超过预算 {}",
            table.store.search_cache().total_bytes(),
            budget
        );
        assert!(
            table.store.search_cache().len() < session_paths.len(),
            "超过预算时必须触发 LRU 驱逐"
        );

        // 写入一份超出单会话上限的超大会话：应回退到流式扫描，返回正确命中且不驱逐已有缓存。
        let giant_body = format!("giant_needle_here {}", "g".repeat(6_000));
        let (giant_paths, _, _) = write_compressed_session(
            &store,
            cwd,
            "ses_giant_999",
            1_728_000_099_000,
            &[(true, &giant_body)],
        )
        .await;

        let cached_before = table.store.search_cache().len();
        assert!(cached_before > 0);
        let (giant_hits, _) = table.search("giant_needle_here", None, 1).await.unwrap();
        assert_eq!(giant_hits.len(), 1);
        assert_eq!(giant_hits[0].session.id, "ses_giant_999");
        assert!(
            !table.store.search_cache().contains(&giant_paths.transcript),
            "超大会话不得进入缓存"
        );
        assert_eq!(
            table.store.search_cache().len(),
            cached_before,
            "超大会话回退流式扫描时不得驱逐已有缓存条目"
        );
        assert!(table.store.search_cache().total_bytes() <= budget);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "手动运行的 300 份合成 .jsonl.zst 会话搜索基准"]
    async fn benchmark_300_compressed_sessions_search() {
        const COUNT: usize = 300;
        let dir = tempfile::tempdir().expect("创建基准目录");
        let store = SessionStore::new(dir.path());
        let cwd = Path::new("/tmp/bench-search-300");
        let mut transcript_paths = Vec::with_capacity(COUNT);

        for i in 0..COUNT {
            let id = format!("ses_sbench_{i:04}");
            let created_at_ms = 1_728_000_000_000 + (i as u64) * 1000;
            let mut msgs: Vec<(bool, String)> = Vec::with_capacity(20);
            for m in 0..20 {
                let text = if i < 3 && m == 15 {
                    format!(
                        "session {i} msg {m} contains rare_bench_token_xyz {}",
                        "lorem ipsum dolor sit amet ".repeat(16)
                    )
                } else {
                    format!(
                        "session {i} msg {m} regular conversation payload {}",
                        "lorem ipsum dolor sit amet ".repeat(16)
                    )
                };
                msgs.push((m % 2 == 0, text));
            }
            let refs: Vec<(bool, &str)> = msgs.iter().map(|(u, s)| (*u, s.as_str())).collect();
            let (paths, _, _) =
                write_compressed_session(&store, cwd, &id, created_at_ms, &refs).await;
            transcript_paths.push(paths.transcript);
        }

        // 先预热列表缓存，使端到端测试聚焦搜索扫描本身（也单独测纯扫描阶段）。
        let table = SessionTable::new(dir.path(), false);
        let _ = table.list_unlocked().await.unwrap();

        // 1. 基线串行扫描（300 份全部扫描；仅 3 份命中，后续冷/热搜索以 limit=20 覆盖完整 300 份）
        let serial_start = Instant::now();
        let mut serial_hits = 0usize;
        for path in &transcript_paths {
            if !scan(path, "rare_bench_token_xyz").is_empty() {
                serial_hits += 1;
            }
        }
        let serial_elapsed = serial_start.elapsed();
        assert_eq!(serial_hits, 3);

        // 2. 冷并行搜索（SessionTable::search 端到端，覆盖全部 300 份，limit=20）
        table.clear_history_views();
        let cold_start = Instant::now();
        let (cold_hits, cold_truncated) = table
            .search("rare_bench_token_xyz", None, 20)
            .await
            .unwrap();
        let cold_elapsed = cold_start.elapsed();
        assert_eq!(cold_hits.len(), 3);
        assert!(!cold_truncated);
        assert_eq!(table.store.search_cache().len(), COUNT);

        // 3. 热缓存搜索（SessionTable::search 端到端，5 次取均值）
        table.store.search_cache().reset_counters();
        let warm_start = Instant::now();
        for _ in 0..5 {
            let (warm_hits, warm_truncated) = table
                .search("rare_bench_token_xyz", None, 20)
                .await
                .unwrap();
            assert_eq!(warm_hits.len(), 3);
            assert!(!warm_truncated);
        }
        let warm_e2e_avg = warm_start.elapsed() / 5;
        let (warm_cache_hits, warm_cache_misses) = table.store.search_cache().counters();
        assert_eq!(warm_cache_misses, 0);
        assert_eq!(warm_cache_hits, COUNT * 5);

        // 4. 纯热内存语料扫描（不含 list_unlocked 的目录 stat，5 次取均值）
        let opt_paths: Vec<Option<PathBuf>> = transcript_paths.iter().cloned().map(Some).collect();
        let warm_scan_start = Instant::now();
        for _ in 0..5 {
            let res = scan_warm_prefix(
                &opt_paths,
                "rare_bench_token_xyz",
                20,
                table.store.search_cache(),
            );
            assert_eq!(res.consumed, COUNT);
            assert_eq!(res.hits.len(), 3);
        }
        let warm_scan_avg = warm_scan_start.elapsed() / 5;

        eprintln!(
            "\n=== Session Search Benchmark (300 .jsonl.zst transcripts) ===\n\
             serial baseline (scan x300):     {:>8.2} ms\n\
             cold parallel (search e2e):      {:>8.2} ms  (speedup: {:.2}x)\n\
             warm cache (search e2e avg x5):  {:>8.2} ms  (speedup: {:.2}x)\n\
             warm cache (in-mem scan avg x5): {:>8.3} ms  (cache bytes: {} KiB)\n",
            serial_elapsed.as_secs_f64() * 1000.0,
            cold_elapsed.as_secs_f64() * 1000.0,
            serial_elapsed.as_secs_f64() / cold_elapsed.as_secs_f64(),
            warm_e2e_avg.as_secs_f64() * 1000.0,
            serial_elapsed.as_secs_f64() / warm_e2e_avg.as_secs_f64(),
            warm_scan_avg.as_secs_f64() * 1000.0,
            table.store.search_cache().total_bytes() / 1024,
        );
    }
}
