//! transcript 的存储和原子历史重写。
//!
//! 普通会话是逐行 JSONL；开启 zstd 压缩的新会话是 `.jsonl.zst`，由独立的完整帧拼接。
//! 两种格式的读写都封装在这里，上层只接触 [`Entry`]。

use moc_i18n::t;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::CoreError;

use super::entries::Entry;
use super::history_cache::HistoryCache;
use super::log;

/// 不超过该长度的记录直接在异步线程压缩：spawn_blocking 的调度开销比压缩本身还大。
const INLINE_COMPRESS_LIMIT: usize = 64 * 1024;
/// 每个会话中单个插件的状态序列化上限；读写都受此限制。
const PLUGIN_STATE_MAX_BYTES: usize = 1024 * 1024;

/// 一个会话的 transcript 和 sidecar 路径。
#[derive(Debug, Clone)]
pub struct SessionPaths {
    pub transcript: PathBuf,
    pub sidecar: PathBuf,
    history_cache: Arc<OnceLock<HistoryCache>>,
}

impl SessionPaths {
    pub fn new(transcript: PathBuf, sidecar: PathBuf) -> Self {
        Self {
            transcript,
            sidecar,
            history_cache: Arc::new(OnceLock::new()),
        }
    }

    pub(super) fn history_cache(&self) -> &HistoryCache {
        // 初始化依赖本会话的 sidecar；克隆必须共享同一个尚未初始化的缓存。
        self.history_cache
            .get_or_init(|| HistoryCache::new(&self.sidecar))
    }

    pub(crate) fn history_cache_dir(&self) -> &Path {
        self.history_cache().directory()
    }

    pub(crate) fn ensure_history_cache(&self) -> std::io::Result<()> {
        self.history_cache().ensure().map(drop)
    }

    pub(crate) fn clear_history_cache(&self) {
        if let Some(cache) = self.history_cache.get() {
            cache.clear();
        }
    }

    pub(crate) fn urlfs_root(&self) -> PathBuf {
        if self.compressed() {
            self.history_cache_dir().join("urlfs")
        } else {
            self.sidecar.join("urlfs")
        }
    }

    /// 会话日志是否使用 zstd 压缩；扩展名在会话创建时固定。
    pub fn compressed(&self) -> bool {
        self.transcript
            .extension()
            .is_some_and(|extension| extension == "zst")
    }

    pub fn lock_file(&self, session_id: &str) -> PathBuf {
        self.transcript
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{session_id}.lock"))
    }

    pub fn plans(&self) -> PathBuf {
        self.sidecar.join("plans")
    }

    pub fn jobs(&self) -> PathBuf {
        self.sidecar.join("jobs")
    }

    /// 面向用户的会话工件目录：`<sidecar>/artifacts/<name>`，允许模型经 `write`/`edit` 主动写入 `artifact://artifacts/<name>`。
    pub fn artifacts(&self) -> PathBuf {
        self.sidecar.join("artifacts")
    }

    /// 工具截断输出与 `web_fetch` 网页快照目录：`<sidecar>/outputs/`，只读暴露为 `artifact://outputs/<file>`。
    pub fn outputs(&self) -> PathBuf {
        self.sidecar.join("outputs")
    }

    /// 会话私有交互组件目录：`<sidecar>/widgets/<name>.html`，仅允许 `artifact://widgets/*.html` 读写。
    pub fn widgets(&self) -> PathBuf {
        self.sidecar.join("widgets")
    }

    /// 会话私有矢量画板目录：`<sidecar>/sketches/<name>.json`，仅允许 `artifact://sketches/*.json` 读写。
    pub fn sketches(&self) -> PathBuf {
        self.sidecar.join("sketches")
    }

    /// 会话生成的图片产物目录：`<sidecar>/images/<name>.<ext>`，经 `artifact://images/<name>` 只读访问。
    pub fn images(&self) -> PathBuf {
        self.sidecar.join("images")
    }

    /// 沿 `ses_` 目录链向上回溯至顶层根会话的 sidecar 目录（代理树与目录树同构）。
    pub fn root_sidecar(&self) -> &Path {
        let mut current = self.sidecar.as_path();
        while is_session_directory(current)
            && let Some(parent) = current.parent()
            && is_session_directory(parent)
        {
            current = parent;
        }
        current
    }

    /// 会话共享的浏览器产物目录：`<root_sidecar>/browser/`，对应 `artifact://browser/<file>`。
    /// 浏览器实例由根会话持有并与 `browser` 子代理共享，落到根 sidecar 确保父子会话都能解析同一 URI。
    pub fn browser(&self) -> PathBuf {
        self.root_sidecar().join("browser")
    }

    /// WebUI 上传的文件：`<sidecar>/uploads/<sha256>/<文件名>`，按内容寻址去重。
    pub fn uploads(&self) -> PathBuf {
        self.sidecar.join("uploads")
    }

    pub fn compaction(&self) -> PathBuf {
        self.sidecar.join("compaction")
    }

    /// 诊断不属于模型可以回查的 `history://compaction/` 归档。
    pub fn compaction_diagnostics(&self) -> PathBuf {
        self.sidecar.join("compaction-diagnostics")
    }

    /// 一个插件在本会话里的 KV 状态文件；插件之间使用独立文件隔离。
    pub fn plugin_state(&self, plugin: &str) -> PathBuf {
        self.sidecar.join("plugins").join(format!("{plugin}.json"))
    }
}

/// 单个会话的 JSONL 文件句柄；磁盘上还没有文件时延迟创建。
///
/// 新会话创建时只登记内存，第一条消息 entry 才把 header（以及已缓冲的簿记
/// 条目）真正写入磁盘。这样只有配置变更、从未产生对话内容的空会话不会留下
/// JSONL 文件，也不会出现在 `session/list` 里。
pub struct SessionFile {
    path: PathBuf,
    format: log::Format,
    file: tokio::sync::Mutex<Option<File>>,
    revision: RwLock<crate::hashline::SnapshotId>,
}

mod listing;
mod transcript;
pub(super) use listing::CachedListing;
use listing::read_session_info_sync;
pub use transcript::read_entries_sync;

pub(super) const AGENT_MESSAGE_WINDOW: usize = 128;

type Listings = HashMap<PathBuf, (crate::hashline::SnapshotId, Option<CachedListing>)>;
const LISTING_CACHE: &str = ".session-list-v11.json";
const LISTING_CACHE_BYTES: u64 = 16 * 1024 * 1024;
/// 限制单次冷扫描并行解压线程数，避免多核机器在 `spawn_blocking` 内创建过多 OS 线程。
const MAX_DECODE_WORKERS: usize = 8;
const OBSOLETE_LISTING_CACHES: [&str; 10] = [
    ".session-list-v1.json",
    ".session-list-v2.json",
    ".session-list-v3.json",
    ".session-list-v4.json",
    ".session-list-v5.json",
    ".session-list-v6.json",
    ".session-list-v7.json",
    ".session-list-v8.json",
    ".session-list-v9.json",
    ".session-list-v10.json",
];

type ScanOutcome = Result<Arc<Vec<PersistedSessionSummary>>, String>;

struct InFlightScan {
    id: u64,
    epoch: u64,
    rx: tokio::sync::watch::Receiver<Option<ScanOutcome>>,
}

struct PendingCacheWrite {
    generation: u64,
    snapshot: Listings,
}

struct CacheWriterState {
    pending: Option<PendingCacheWrite>,
    next_generation: u64,
    completed_generation: u64,
    running: bool,
}

/// 后台串行写回 `.session-list-v8.json`，避免调用方阻塞在磁盘写入上，同时防止旧快照覆盖新快照。
struct ListingCacheWriter {
    path: PathBuf,
    listing_dirty: Arc<AtomicBool>,
    state: parking_lot::Mutex<CacheWriterState>,
    done_tx: tokio::sync::watch::Sender<u64>,
    #[cfg(test)]
    test_hooks: Arc<StoreTestHooks>,
}

impl ListingCacheWriter {
    fn new(
        path: PathBuf,
        listing_dirty: Arc<AtomicBool>,
        #[cfg(test)] test_hooks: Arc<StoreTestHooks>,
    ) -> Self {
        let (done_tx, _) = tokio::sync::watch::channel(0);
        Self {
            path,
            listing_dirty,
            state: parking_lot::Mutex::new(CacheWriterState {
                pending: None,
                next_generation: 0,
                completed_generation: 0,
                running: false,
            }),
            done_tx,
            #[cfg(test)]
            test_hooks,
        }
    }

    fn schedule(self: &Arc<Self>, snapshot: Listings) {
        let should_spawn = {
            let mut state = self.state.lock();
            state.next_generation += 1;
            let generation = state.next_generation;
            // 新快照直接覆盖尚未写入的旧快照，确保持久化内容单调更新。
            state.pending = Some(PendingCacheWrite {
                generation,
                snapshot,
            });
            if state.running {
                false
            } else {
                state.running = true;
                true
            }
        };
        if should_spawn {
            moc_shared::task::spawn(Arc::clone(self).run_loop());
        }
    }

    async fn run_loop(self: Arc<Self>) {
        struct ResetRunning<'a> {
            writer: &'a ListingCacheWriter,
            disarmed: bool,
        }
        impl Drop for ResetRunning<'_> {
            fn drop(&mut self) {
                if self.disarmed {
                    return;
                }
                let mut state = self.writer.state.lock();
                state.running = false;
                let done = state.completed_generation;
                let _ = self.writer.done_tx.send_replace(done);
            }
        }

        let mut guard = ResetRunning {
            writer: &self,
            disarmed: false,
        };
        loop {
            let next = { self.state.lock().pending.take() };
            let Some(PendingCacheWrite {
                generation,
                snapshot,
            }) = next
            else {
                let mut state = self.state.lock();
                if state.pending.is_some() {
                    continue;
                }
                state.running = false;
                let done = state.completed_generation;
                let _ = self.done_tx.send_replace(done);
                guard.disarmed = true;
                break;
            };

            #[cfg(test)]
            {
                let active = self
                    .test_hooks
                    .active_cache_writes
                    .fetch_add(1, Ordering::SeqCst)
                    + 1;
                self.test_hooks
                    .max_concurrent_cache_writes
                    .fetch_max(active, Ordering::SeqCst);
                self.test_hooks
                    .cache_write_count
                    .fetch_add(1, Ordering::SeqCst);
                let gate = self.test_hooks.cache_write_gate.lock().take();
                if let Some((started, release)) = gate {
                    started.notify_one();
                    release.notified().await;
                }
            }

            let path = self.path.clone();
            let saved =
                moc_shared::task::spawn_blocking(move || write_listing_cache(&path, &snapshot))
                    .await;

            #[cfg(test)]
            self.test_hooks
                .active_cache_writes
                .fetch_sub(1, Ordering::SeqCst);

            match saved {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    self.listing_dirty.store(true, Ordering::Relaxed);
                    tracing::debug!(%error, "会话列表缓存写回失败，下次仍可从日志重建");
                }
                Err(error) => {
                    self.listing_dirty.store(true, Ordering::Relaxed);
                    tracing::debug!(%error, "会话列表缓存写回任务异常中止，下次仍可从日志重建");
                }
            }

            let mut state = self.state.lock();
            state.completed_generation = generation;
            let _ = self.done_tx.send_replace(generation);
        }
    }

    #[cfg(test)]
    async fn flush(&self) {
        let target = self.state.lock().next_generation;
        let mut rx = self.done_tx.subscribe();
        while *rx.borrow_and_update() < target {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct StoreTestHooks {
    pub(crate) scan_count: AtomicUsize,
    pub(crate) lock_probe_count: AtomicUsize,
    pub(crate) cache_write_count: AtomicUsize,
    pub(crate) active_cache_writes: AtomicUsize,
    pub(crate) max_concurrent_cache_writes: AtomicUsize,
    pub(crate) scan_gate:
        parking_lot::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) cache_write_gate:
        parking_lot::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

/// 供单飞扫描任务持有的共享上下文，确保任一调用方被取消时仍能完成并通知其他等待者。
struct ScanContext {
    root: Arc<PathBuf>,
    index: Arc<RwLock<HashMap<String, SessionPaths>>>,
    listings: Arc<RwLock<Listings>>,
    listing_loaded: Arc<AtomicBool>,
    listing_load_lock: Arc<parking_lot::Mutex<()>>,
    listing_dirty: Arc<AtomicBool>,
    in_flight_scan: Arc<parking_lot::Mutex<Option<InFlightScan>>>,
    cache_writer: Arc<ListingCacheWriter>,
    #[cfg(test)]
    test_hooks: Arc<StoreTestHooks>,
}

impl ScanContext {
    async fn run_scan(&self) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        #[cfg(test)]
        {
            self.test_hooks.scan_count.fetch_add(1, Ordering::SeqCst);
            let gate = self.test_hooks.scan_gate.lock().take();
            if let Some((started, release)) = gate {
                started.notify_one();
                release.notified().await;
            }
        }

        let root = Arc::clone(&self.root);
        let index = Arc::clone(&self.index);
        let listings = Arc::clone(&self.listings);
        let listing_loaded = Arc::clone(&self.listing_loaded);
        let listing_load_lock = Arc::clone(&self.listing_load_lock);
        let listing_dirty = Arc::clone(&self.listing_dirty);

        let (result, snapshot_to_persist) = moc_shared::task::spawn_blocking(move || {
            ensure_listing_cache_loaded(&root, &listings, &listing_loaded, &listing_load_lock);

            let paths = journals_under_sync(&root, &root, false, true)?;
            let existing: HashSet<&PathBuf> = paths.iter().collect();
            {
                let mut guard = listings.write();
                let before = guard.len();
                guard.retain(|path, _| existing.contains(path));
                if guard.len() != before {
                    listing_dirty.store(true, Ordering::Relaxed);
                }
            }

            let summaries =
                summaries_for_unlocked_sync(&root, &index, &listings, &listing_dirty, paths);
            let snapshot = if listing_dirty.swap(false, Ordering::AcqRel) {
                Some(listings.read().clone())
            } else {
                None
            };
            Ok::<_, std::io::Error>((summaries, snapshot))
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))??;

        if let Some(snapshot) = snapshot_to_persist {
            self.cache_writer.schedule(snapshot);
        }
        Ok(result)
    }
}

/// 持久化会话列表摘要：包含基本元信息、最近终态、挂起原因、累计用量及是否已写入消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSessionSummary {
    pub info: moc_protocol::methods::SessionInfo,
    pub last_finish_reason: Option<moc_llm::FinishReason>,
    pub last_finish_at_ms: Option<u64>,
    pub suspend_reason: Option<moc_protocol::methods::SuspendReasonKind>,
    pub has_message: bool,
    pub pending_delivery: bool,
    pub retired_actor: bool,
    pub usage: super::state::SessionUsageSnapshot,
    pub swarm: Option<moc_protocol::methods::SessionSwarmStatus>,
}

/// 会话文件的发现、创建、读取和删除。
pub struct SessionStore {
    root: Arc<PathBuf>,
    index: Arc<RwLock<HashMap<String, SessionPaths>>>,
    /// 元信息缓存只在日志版本完全相同时复用；跨进程修改仍以磁盘为准。
    listings: Arc<RwLock<Listings>>,
    listing_loaded: Arc<AtomicBool>,
    listing_load_lock: Arc<parking_lot::Mutex<()>>,
    listing_dirty: Arc<AtomicBool>,
    /// 多个并发刷新共享同一次扫描结果，不再串行排队或阻塞在缓存写入上。
    in_flight_scan: Arc<parking_lot::Mutex<Option<InFlightScan>>>,
    next_scan_id: Arc<AtomicU64>,
    /// 仅由外部写入路径（`cache_listing` 实际变更与 `delete`）递增，避免写后读挂载到旧扫描。
    mutation_epoch: Arc<AtomicU64>,
    cache_writer: Arc<ListingCacheWriter>,
    /// 基于文件修订号的会话可搜索文本内存缓存（受字节预算与 LRU 约束）。
    search_cache: Arc<super::search::SearchCache>,
    #[cfg(test)]
    test_hooks: Arc<StoreTestHooks>,
}

impl SessionStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = Arc::new(root.into());
        let listing_dirty = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let test_hooks = Arc::new(StoreTestHooks::default());
        let cache_writer = Arc::new(ListingCacheWriter::new(
            root.join(LISTING_CACHE),
            Arc::clone(&listing_dirty),
            #[cfg(test)]
            Arc::clone(&test_hooks),
        ));
        Self {
            root,
            index: Arc::new(RwLock::new(HashMap::new())),
            listings: Arc::new(RwLock::new(HashMap::new())),
            listing_loaded: Arc::new(AtomicBool::new(false)),
            listing_load_lock: Arc::new(parking_lot::Mutex::new(())),
            listing_dirty,
            in_flight_scan: Arc::new(parking_lot::Mutex::new(None)),
            next_scan_id: Arc::new(AtomicU64::new(1)),
            mutation_epoch: Arc::new(AtomicU64::new(0)),
            cache_writer,
            search_cache: Arc::new(super::search::SearchCache::new()),
            #[cfg(test)]
            test_hooks,
        }
    }

    pub(super) fn search_cache(&self) -> &Arc<super::search::SearchCache> {
        &self.search_cache
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    #[cfg(test)]
    pub(crate) fn test_hooks(&self) -> &Arc<StoreTestHooks> {
        &self.test_hooks
    }

    #[cfg(test)]
    pub(crate) async fn flush_listing_cache(&self) {
        self.cache_writer.flush().await;
    }

    fn scan_context(&self) -> ScanContext {
        ScanContext {
            root: Arc::clone(&self.root),
            index: Arc::clone(&self.index),
            listings: Arc::clone(&self.listings),
            listing_loaded: Arc::clone(&self.listing_loaded),
            listing_load_lock: Arc::clone(&self.listing_load_lock),
            listing_dirty: Arc::clone(&self.listing_dirty),
            in_flight_scan: Arc::clone(&self.in_flight_scan),
            cache_writer: Arc::clone(&self.cache_writer),
            #[cfg(test)]
            test_hooks: Arc::clone(&self.test_hooks),
        }
    }

    pub(super) fn clear_history_views(&self) {
        for paths in self.index.read().values() {
            paths.clear_history_cache();
        }
        self.search_cache.clear();
    }

    /// 只计算明文 transcript 和 sidecar 的路径，不访问磁盘。
    pub fn paths_for(&self, cwd: &Path, session_id: &str, created_at_ms: u64) -> SessionPaths {
        self.paths_in(
            &self.root.join(encode_cwd(cwd)),
            session_id,
            created_at_ms,
            false,
        )
    }

    /// 只计算压缩 transcript 和 sidecar 的路径，不访问磁盘。
    pub fn paths_for_compressed(
        &self,
        cwd: &Path,
        session_id: &str,
        created_at_ms: u64,
    ) -> SessionPaths {
        self.paths_in(
            &self.root.join(encode_cwd(cwd)),
            session_id,
            created_at_ms,
            true,
        )
    }

    /// 子代理路径：transcript 和父会话的 transcript 同目录，父会话的 sidecar 目录
    /// 就是它的容器。代理树因此和目录树同构，删除父会话会一并删除整棵子树。
    ///
    /// 父会话在磁盘上不存在（从未写盘的父会话）时按顶层布局推导落点，保证子代理仍
    /// 写在自己的父目录里：sidecar 目录名永远等于会话 ID。
    pub async fn paths_for_child(
        &self,
        cwd: &Path,
        parent_session_id: &str,
        session_id: &str,
        created_at_ms: u64,
        compressed: bool,
    ) -> Result<SessionPaths, CoreError> {
        let parent_sidecar = match self.find(parent_session_id).await? {
            Some(paths) => paths.sidecar,
            None => self.paths_for(cwd, parent_session_id, 0).sidecar,
        };
        Ok(self.paths_in(&parent_sidecar, session_id, created_at_ms, compressed))
    }

    /// 会话日志和 sidecar 的位置；`directory` 是它们共同的父目录。
    fn paths_in(
        &self,
        directory: &Path,
        session_id: &str,
        created_at_ms: u64,
        compressed: bool,
    ) -> SessionPaths {
        SessionPaths::new(
            directory.join(format!(
                "{}_{}.jsonl{}",
                timestamp_name(created_at_ms),
                session_id,
                if compressed { ".zst" } else { "" }
            )),
            directory.join(session_id),
        )
    }

    /// 读取单个插件状态；文件缺失视为空，损坏只影响该插件调用。
    pub async fn read_plugin_state(
        &self,
        paths: &SessionPaths,
        plugin: &str,
    ) -> Result<BTreeMap<String, serde_json::Value>, CoreError> {
        let path = paths.plugin_state(plugin);
        let file = match File::open(&path).await {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new());
            }
            Err(error) => {
                return Err(CoreError::Session(
                    t!("core.err.plugin_state_read", error = error).into_owned(),
                ));
            }
        };
        let mut bytes = Vec::new();
        file.take((PLUGIN_STATE_MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > PLUGIN_STATE_MAX_BYTES {
            return Err(CoreError::Session(
                t!("core.err.plugin_state_too_big").into_owned(),
            ));
        }
        serde_json::from_slice(&bytes).map_err(|error| {
            CoreError::Session(
                t!(
                    "core.err.plugin_state_corrupt",
                    path = path.display().to_string(),
                    error = error
                )
                .into_owned(),
            )
        })
    }

    /// 原子替换单个插件状态文件；写入前检查序列化大小。
    pub async fn write_plugin_state(
        &self,
        paths: &SessionPaths,
        plugin: &str,
        state: &BTreeMap<String, serde_json::Value>,
    ) -> Result<(), CoreError> {
        let path = paths.plugin_state(plugin);
        let bytes = serde_json::to_vec(state).map_err(|error| {
            CoreError::Session(t!("core.err.plugin_state_serialize", error = error).into_owned())
        })?;
        if bytes.len() > PLUGIN_STATE_MAX_BYTES {
            return Err(CoreError::Session(
                t!(
                    "core.err.plugin_state_write_big",
                    mib = PLUGIN_STATE_MAX_BYTES / (1024 * 1024)
                )
                .into_owned(),
            ));
        }
        let parent = path.parent().ok_or_else(|| {
            CoreError::Session(t!("core.err.plugin_state_no_parent").into_owned())
        })?;
        fs::create_dir_all(parent).await?;
        let temp = parent.join(format!(".{plugin}.tmp-{}", crate::ids::entry_id()));
        let result = async {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut file = options.open(&temp).await?;
            file.write_all(&bytes).await?;
            file.flush().await?;
            file.sync_data().await?;
            drop(file);
            fs::rename(&temp, &path).await?;
            Ok::<(), CoreError>(())
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&temp).await;
        }
        result
    }

    /// 按会话 ID 查找路径，必要时扫描磁盘目录。
    pub async fn find(&self, session_id: &str) -> Result<Option<SessionPaths>, CoreError> {
        if let Some(paths) = self.index.read().get(session_id).cloned() {
            return Ok(Some(paths));
        }
        Ok(self.find_in(session_id, self.journals(false).await?))
    }

    /// 子代理所在目录就是父会话的 sidecar，索引未命中时只在上一级查找父日志。
    pub(super) async fn parent_journal(
        &self,
        sidecar: &Path,
        id: &str,
    ) -> Result<Option<PathBuf>, CoreError> {
        if let Some(paths) = self.index.read().get(id) {
            return Ok(Some(paths.transcript.clone()));
        }
        let directory = sidecar.parent().expect("父会话目录位于会话库内");
        let paths = self.child_journals(directory, false).await?;
        Ok(self.find_in(id, paths).map(|paths| paths.transcript))
    }

    fn find_in(&self, session_id: &str, journals: Vec<PathBuf>) -> Option<SessionPaths> {
        let suffix = format!("_{session_id}");
        for path in journals {
            let matches = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| {
                    name.strip_suffix(".jsonl.zst")
                        .or_else(|| name.strip_suffix(".jsonl"))
                })
                .is_some_and(|stem| stem.ends_with(&suffix));
            if matches {
                let paths = SessionPaths::new(
                    path.clone(),
                    path.parent().unwrap_or(&self.root).join(session_id),
                );
                self.index
                    .write()
                    .insert(session_id.to_owned(), paths.clone());
                return Some(paths);
            }
        }
        None
    }

    /// 遍历目录树找出全部会话日志：第一层是工作目录分桶，再往下只进会话目录。
    ///
    /// 子代理日志落在父会话目录里，所以「再深一层」就等于「代理树的一层」；只进
    /// `ses_` 目录也能把 jobs、artifacts、plans、compaction 这些同级目录挡在外面。
    /// 维护扫描另外纳入恢复备份和 compaction 归档，保护仅在旧历史中引用的产物。
    pub(super) async fn journals(&self, include_archives: bool) -> Result<Vec<PathBuf>, CoreError> {
        self.journals_under(&self.root, include_archives, true)
            .await
    }

    async fn journals_under(
        &self,
        root: &Path,
        include_archives: bool,
        recursive: bool,
    ) -> Result<Vec<PathBuf>, CoreError> {
        let store_root = Arc::clone(&self.root);
        let root = root.to_owned();
        moc_shared::task::spawn_blocking(move || {
            journals_under_sync(&store_root, &root, include_archives, recursive)
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
        .map_err(Into::into)
    }

    /// 打开 transcript 用于追加。
    pub async fn open(&self, paths: &SessionPaths) -> Result<SessionFile, CoreError> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(&paths.transcript)
            .await?;
        let revision = RwLock::new(crate::hashline::SnapshotId::from_metadata(
            &file.metadata().await?,
        ));
        Ok(SessionFile {
            path: paths.transcript.clone(),
            format: log::format(&paths.transcript),
            file: tokio::sync::Mutex::new(Some(file)),
            revision,
        })
    }

    /// 读取并反序列化完整历史。
    ///
    /// 明文最后一段不以换行结束时视为写者追加到一半，直接丢弃；压缩会话忽略不完整的
    /// 最后一帧。中间记录或完整帧损坏仍然报错。
    pub async fn read_entries(&self, paths: &SessionPaths) -> Result<Vec<Entry>, CoreError> {
        let path = paths.transcript.clone();
        moc_shared::task::spawn_blocking(move || {
            let mut entries = Vec::new();
            read_entries_sync(&path, &mut |entry| {
                entries.push(entry);
                Ok(())
            })?;
            Ok(entries)
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
    }

    /// 权限预览只回放会话摘要，不准备全文、索引、锁或可写副本。
    pub(super) async fn permission_info(
        &self,
        paths: &SessionPaths,
    ) -> Result<moc_protocol::SessionInfo, CoreError> {
        let path = paths.transcript.clone();
        moc_shared::task::spawn_blocking(move || {
            read_session_info_sync(&path)?
                .map(|(listing, _)| listing.info)
                .ok_or_else(|| {
                    CoreError::Session(moc_i18n::t!("core.err.session_id_mismatch").into_owned())
                })
        })
        .await
        .map_err(|e| CoreError::Session(e.to_string()))?
    }

    pub async fn read_state(
        &self,
        paths: &SessionPaths,
    ) -> Result<super::state::SessionState, CoreError> {
        let path = paths.transcript.clone();
        moc_shared::task::spawn_blocking(move || {
            let mut replay = super::archive::Replayer::default();
            read_entries_sync(&path, &mut |entry| replay.push(entry))?;
            replay.finish()
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?
    }

    pub(super) fn cache_listing(
        &self,
        path: &Path,
        revision: crate::hashline::SnapshotId,
        entry: Option<CachedListing>,
    ) {
        let mut listings = self.listings.write();
        if cache_listing_in(&mut listings, &self.listing_dirty, path, revision, entry) {
            self.mutation_epoch.fetch_add(1, Ordering::Release);
        }
    }

    /// 只在日志版本变化时扫描元信息，并按更新时间从新到旧排序。
    /// 只有 header、或只有簿记条目（换模型/权限/引擎等，没有任何消息）的
    /// 会话不会出现在列表里。
    pub async fn list(&self) -> Result<Vec<moc_protocol::methods::SessionInfo>, CoreError> {
        Ok(self
            .list_summaries()
            .await?
            .into_iter()
            .map(|summary| summary.info)
            .collect())
    }

    /// 扫描会话列表，并附带每条会话最近一次写入的结束原因（供侧栏冷恢复异常态）。
    pub async fn list_with_finish_reasons(
        &self,
    ) -> Result<
        Vec<(
            moc_protocol::methods::SessionInfo,
            Option<moc_llm::FinishReason>,
        )>,
        CoreError,
    > {
        Ok(self
            .list_summaries()
            .await?
            .into_iter()
            .map(|summary| (summary.info, summary.last_finish_reason))
            .collect())
    }

    /// 扫描会话列表，返回包含结束原因、挂起原因、消息标记及跨进程锁投影的完整冷摘要。
    pub async fn list_summaries(&self) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let mut result = self.list_summaries_unlocked().await?;
        let ids: Vec<String> = result
            .iter()
            .map(|summary| summary.info.id.clone())
            .collect();
        let mut locks = self.probe_locks(ids).await?;
        for summary in &mut result {
            summary.info.lock = locks.remove(&summary.info.id);
        }
        Ok(result)
    }

    /// 扫描会话列表但不探测 `.lock` 文件；按更新时间降序、ID 升序稳定排序。
    pub async fn list_summaries_unlocked(&self) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        let scanned = self.scan_summaries_unlocked().await?;
        let mut result = (*scanned).clone();
        result.sort_by(|left, right| {
            right
                .info
                .updated_at_ms
                .cmp(&left.info.updated_at_ms)
                .then_with(|| left.info.id.cmp(&right.info.id))
        });
        Ok(result)
    }

    /// 单飞无锁扫描：并发纯读共享同一次后台批量扫描结果，且不阻塞在缓存写回上。
    ///
    /// 若本实例在在途扫描启动后发生过 `cache_listing` 变更或 `delete`，先等旧扫描收尾再补跑
    /// 一轮新扫描，避免叠加并发 I/O，同时保证写后读不会退回旧快照。
    pub(super) async fn scan_summaries_unlocked(
        &self,
    ) -> Result<Arc<Vec<PersistedSessionSummary>>, CoreError> {
        let required_epoch = self.mutation_epoch.load(Ordering::Acquire);
        loop {
            let (mut rx, stale_wait) = {
                let mut slot = self.in_flight_scan.lock();
                if let Some(in_flight) = slot.as_ref() {
                    if in_flight.epoch >= required_epoch {
                        (in_flight.rx.clone(), false)
                    } else {
                        (in_flight.rx.clone(), true)
                    }
                } else {
                    let scan_id = self.next_scan_id.fetch_add(1, Ordering::Relaxed);
                    // 在持有槽位锁且尚未 spawn 时采样 epoch，确保后续磁盘遍历不会早于该代号。
                    let scan_epoch = self.mutation_epoch.load(Ordering::Acquire);
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    *slot = Some(InFlightScan {
                        id: scan_id,
                        epoch: scan_epoch,
                        rx: rx.clone(),
                    });
                    let context = self.scan_context();
                    moc_shared::task::spawn(async move {
                        struct ClearOnDrop {
                            slot: Arc<parking_lot::Mutex<Option<InFlightScan>>>,
                            id: u64,
                        }
                        impl Drop for ClearOnDrop {
                            fn drop(&mut self) {
                                let mut guard = self.slot.lock();
                                if guard
                                    .as_ref()
                                    .is_some_and(|in_flight| in_flight.id == self.id)
                                {
                                    *guard = None;
                                }
                            }
                        }

                        let _clear = ClearOnDrop {
                            slot: Arc::clone(&context.in_flight_scan),
                            id: scan_id,
                        };
                        let outcome = context
                            .run_scan()
                            .await
                            .map(Arc::new)
                            .map_err(|error| error.to_string());
                        // 先清槽位再广播，确保刚收到结果的下一次调用能启动新扫描。
                        drop(_clear);
                        let _ = tx.send(Some(outcome));
                    });
                    (rx, false)
                }
            };

            if stale_wait {
                while rx.borrow_and_update().is_none() {
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
                continue;
            }

            loop {
                if let Some(outcome) = rx.borrow_and_update().as_ref() {
                    return match outcome {
                        Ok(summaries) => Ok(Arc::clone(summaries)),
                        Err(message) => Err(CoreError::Session(message.clone())),
                    };
                }
                if rx.changed().await.is_err() {
                    return Err(CoreError::Session("会话列表扫描任务异常中止".into()));
                }
            }
        }
    }

    /// 批量在 `spawn_blocking` 中探测指定会话的 `.lock` 文件持有者，不在 Tokio 工作线程上执行阻塞系统调用。
    pub(super) async fn probe_locks(
        &self,
        session_ids: Vec<String>,
    ) -> Result<HashMap<String, moc_protocol::methods::SessionLockInfo>, CoreError> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let targets: Vec<(String, PathBuf)> = {
            let index = self.index.read();
            session_ids
                .into_iter()
                .filter_map(|id| {
                    let lock_path = index.get(&id)?.lock_file(&id);
                    Some((id, lock_path))
                })
                .collect()
        };
        if targets.is_empty() {
            return Ok(HashMap::new());
        }
        #[cfg(test)]
        self.test_hooks
            .lock_probe_count
            .fetch_add(targets.len(), Ordering::SeqCst);

        moc_shared::task::spawn_blocking(move || {
            let mut locks = HashMap::new();
            for (id, lock_path) in targets {
                if let Some(info) = super::lock::read(lock_path) {
                    locks.insert(id, info);
                }
            }
            locks
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))
    }

    /// 直接关系只看一层；恢复查询才需要遍历整棵子树。
    pub(super) async fn child_journals(
        &self,
        sidecar: &Path,
        recursive: bool,
    ) -> Result<Vec<PathBuf>, CoreError> {
        self.journals_under(sidecar, false, recursive).await
    }

    /// 批量扫描给定路径列表的无锁摘要（用于代理树和子会话恢复查询，不在 Tokio 线程阻塞）。
    pub(super) async fn summaries_for_unlocked(
        &self,
        paths: Vec<PathBuf>,
    ) -> Result<Vec<PersistedSessionSummary>, CoreError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let root = Arc::clone(&self.root);
        let index = Arc::clone(&self.index);
        let listings = Arc::clone(&self.listings);
        let listing_loaded = Arc::clone(&self.listing_loaded);
        let listing_load_lock = Arc::clone(&self.listing_load_lock);
        let listing_dirty = Arc::clone(&self.listing_dirty);
        let (summaries, snapshot_to_persist) = moc_shared::task::spawn_blocking(move || {
            ensure_listing_cache_loaded(&root, &listings, &listing_loaded, &listing_load_lock);
            let summaries =
                summaries_for_unlocked_sync(&root, &index, &listings, &listing_dirty, paths);
            let snapshot = if listing_dirty.swap(false, Ordering::AcqRel) {
                Some(listings.read().clone())
            } else {
                None
            };
            (summaries, snapshot)
        })
        .await
        .map_err(|error| CoreError::Session(error.to_string()))?;
        if let Some(snapshot) = snapshot_to_persist {
            self.cache_writer.schedule(snapshot);
        }
        Ok(summaries)
    }

    /// 删除 transcript 和 sidecar；调用方须在删除期间持有写租约，结束后再释放。
    ///
    /// sidecar 目录同时是子代理 transcript 的容器，所以删除父会话会一并删除整棵
    /// 子代理子树（与代理树、目录树同构）。
    pub async fn delete(&self, session_id: &str, paths: &SessionPaths) -> Result<(), CoreError> {
        match fs::remove_file(&paths.transcript).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        // transcript 已不存在，即使 sidecar 清理失败也不能留下可复用的索引。
        self.index.write().remove(session_id);
        self.search_cache.evict(&paths.transcript);
        self.search_cache.evict_under(&paths.sidecar);
        self.mutation_epoch.fetch_add(1, Ordering::Release);
        match fs::remove_dir_all(&paths.sidecar).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
}

/// 进程内仅加载一次磁盘列表缓存，并顺带清理旧版本缓存文件。
fn ensure_listing_cache_loaded(
    root: &Path,
    listings: &RwLock<Listings>,
    listing_loaded: &AtomicBool,
    listing_load_lock: &parking_lot::Mutex<()>,
) {
    if listing_loaded.load(Ordering::Acquire) {
        return;
    }
    let _guard = listing_load_lock.lock();
    if listing_loaded.load(Ordering::Acquire) {
        return;
    }
    // v1..v9 投影字段不完整（v9 缺少终态时间戳与旧蜂群活跃工蜂数补齐）；旧缓存作废。
    for obsolete in OBSOLETE_LISTING_CACHES {
        let _ = std::fs::remove_file(root.join(obsolete));
    }
    let cached = read_listing_cache(&root.join(LISTING_CACHE));
    let mut guard = listings.write();
    for (path, info) in cached {
        guard.entry(path).or_insert(info);
    }
    listing_loaded.store(true, Ordering::Release);
}

/// 这是派生缓存而非日志；不完整、旧版本或损坏的内容都不影响会话恢复。
fn read_listing_cache(path: &Path) -> Listings {
    use std::io::Read;
    let result = (|| -> std::io::Result<Listings> {
        let file = std::fs::File::open(path)?;
        let mut bytes = Vec::new();
        file.take(LISTING_CACHE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LISTING_CACHE_BYTES {
            return Ok(Listings::new());
        }
        serde_json::from_slice(&bytes).map_err(std::io::Error::other)
    })();
    match result {
        Ok(cached) => cached,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(%error, "会话列表缓存无效，将从日志重建");
            }
            Listings::new()
        }
    }
}

fn write_listing_cache(path: &Path, cached: &Listings) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().expect("列表缓存位于会话根目录");
    let _lock = crate::cache::CacheDir::lock(dir)?;
    let mut temp = crate::cache::pending_file(dir, ".session-list.tmp")?;
    {
        let limited = crate::cache::LimitedWriter::new(
            temp.as_file_mut(),
            LISTING_CACHE_BYTES,
            "会话列表缓存超过上限",
        );
        let mut writer = std::io::BufWriter::new(limited);
        let result = serde_json::to_writer(&mut writer, cached)
            .map_err(std::io::Error::from)
            .and_then(|()| writer.flush());
        // 会话太多时只使用内存索引，不发布残缺缓存。
        if let Err(error) = result {
            return match error.kind() {
                std::io::ErrorKind::FileTooLarge => Ok(()),
                _ => Err(error),
            };
        }
    }
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// 会话目录的目录名就是会话 ID。子代理按父会话目录归档，所以识别它就等于识别
/// 代理树的下一层。
fn is_session_directory(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(crate::ids::SESSION_PREFIX))
}

fn cache_listing_in(
    listings: &mut Listings,
    listing_dirty: &AtomicBool,
    path: &Path,
    revision: crate::hashline::SnapshotId,
    mut entry: Option<CachedListing>,
) -> bool {
    if let Some((stored_revision, stored_entry)) = listings.get(path)
        && *stored_revision == revision
    {
        if let (Some(new), Some(old)) = (&mut entry, stored_entry)
            && new.info.id == old.info.id
        {
            new.agent_message = old.agent_message;
        }
        if stored_entry == &entry {
            return false;
        }
    }
    listings.insert(path.to_owned(), (revision, entry));
    listing_dirty.store(true, Ordering::Relaxed);
    true
}

fn journals_under_sync(
    store_root: &Path,
    root: &Path,
    include_archives: bool,
    recursive: bool,
) -> std::io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_owned()];
    while let Some(directory) = pending.pop() {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                if recursive
                    && (directory == store_root
                        || is_session_directory(&path)
                        || (include_archives
                            && is_session_directory(&directory)
                            && entry.file_name() == "compaction"))
                {
                    pending.push(path);
                }
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let archive = include_archives
                && ((name.contains(".jsonl.") && name.ends_with(".bak"))
                    || (directory
                        .file_name()
                        .is_some_and(|name| name == "compaction")
                        && (name.ends_with(".md") || super::packed::is_packed(&path))));
            if super::maintenance::journal_path(&path).is_some() || archive {
                found.push(path);
            }
        }
    }
    Ok(found)
}

fn summaries_for_unlocked_sync(
    root: &Path,
    index: &RwLock<HashMap<String, SessionPaths>>,
    listings: &RwLock<Listings>,
    listing_dirty: &AtomicBool,
    paths: Vec<PathBuf>,
) -> Vec<PersistedSessionSummary> {
    let mut meta_checked = Vec::with_capacity(paths.len());
    for path in paths {
        match std::fs::metadata(&path) {
            Ok(metadata) => {
                meta_checked.push((path, crate::hashline::SnapshotId::from_metadata(&metadata)));
            }
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "会话文件无法读取，已从 session/list 跳过");
            }
        }
    }

    let mut resolved: Vec<(PathBuf, Option<CachedListing>)> =
        Vec::with_capacity(meta_checked.len());
    let mut misses: Vec<(PathBuf, crate::hashline::SnapshotId)> = Vec::new();
    {
        let cache = listings.read();
        for (path, revision) in meta_checked {
            if let Some((stored, entry)) = cache.get(&path)
                && *stored == revision
            {
                resolved.push((path, entry.clone()));
            } else {
                misses.push((path, revision));
            }
        }
    }

    if !misses.is_empty() {
        let decoded = decode_misses_bounded(&misses);
        let mut to_cache = Vec::new();
        for (path, revision, entry, stable) in decoded {
            if stable {
                to_cache.push((path.clone(), revision, entry.clone()));
            }
            resolved.push((path, entry));
        }
        if !to_cache.is_empty() {
            let mut cache = listings.write();
            for (path, revision, entry) in to_cache {
                cache_listing_in(&mut cache, listing_dirty, &path, revision, entry);
            }
        }
    }

    let mut result = Vec::with_capacity(resolved.len());
    let mut index_updates: Vec<(String, SessionPaths)> = Vec::new();
    {
        let index_guard = index.read();
        for (path, entry) in resolved {
            let Some(mut item) = entry else { continue };
            item.info.lock = None;
            if index_guard
                .get(&item.info.id)
                .is_none_or(|existing| existing.transcript != path)
            {
                let directory = path.parent().unwrap_or(root);
                let sidecar = directory.join(&item.info.id);
                index_updates.push((item.info.id.clone(), SessionPaths::new(path, sidecar)));
            }
            result.push(PersistedSessionSummary {
                info: item.info,
                last_finish_reason: item.last_finish_reason,
                last_finish_at_ms: item.last_finish_at_ms,
                suspend_reason: item.suspend_reason,
                has_message: item.has_message,
                pending_delivery: item.pending_delivery,
                retired_actor: item.retired_actor,
                usage: item.usage,
                swarm: item.swarm,
            });
        }
    }
    if !index_updates.is_empty() {
        let mut index_guard = index.write();
        for (id, paths) in index_updates {
            index_guard.insert(id, paths);
        }
    }
    result
}

type DecodedMiss = (
    PathBuf,
    crate::hashline::SnapshotId,
    Option<CachedListing>,
    bool,
);

/// 有界并行解压未命中的会话日志，并发度受限于 `available_parallelism` 与 `MAX_DECODE_WORKERS`。
fn decode_misses_bounded(misses: &[(PathBuf, crate::hashline::SnapshotId)]) -> Vec<DecodedMiss> {
    let decode_one = |(path, revision): &(PathBuf, crate::hashline::SnapshotId)| -> DecodedMiss {
        let entry = listed_session_sync(path);
        // 扫描期间写者可能追加；只缓存前后版本一致的结果，不能把旧投影贴到新版本上。
        let stable = std::fs::metadata(path).is_ok_and(|metadata| {
            crate::hashline::SnapshotId::from_metadata(&metadata) == *revision
        });
        (path.clone(), *revision, entry, stable)
    };

    if misses.len() <= 1 {
        return misses.iter().map(decode_one).collect();
    }

    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .min(MAX_DECODE_WORKERS)
        .min(misses.len())
        .max(1);

    let next = AtomicUsize::new(0);
    let mut output = Vec::with_capacity(misses.len());
    let mut first_panic = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers - 1);
        for _ in 0..(workers - 1) {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= misses.len() {
                        break;
                    }
                    local.push(decode_one(&misses[idx]));
                }
                local
            }));
        }
        loop {
            let idx = next.fetch_add(1, Ordering::Relaxed);
            if idx >= misses.len() {
                break;
            }
            output.push(decode_one(&misses[idx]));
        }
        for handle in handles {
            match handle.join() {
                Ok(mut local) => output.append(&mut local),
                Err(payload) => {
                    first_panic.get_or_insert(payload);
                }
            }
        }
    });
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
    output
}

/// 列表用的会话元信息；单个文件损坏时只跳过它并告警，不让整个列表不可用。
fn listed_session_sync(path: &Path) -> Option<CachedListing> {
    match read_session_info_sync(path) {
        Ok(Some((entry, true))) => Some(entry),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "会话文件无法读取，已从 session/list 跳过");
            None
        }
    }
}

/// 把 cwd 编码成 omp 风格的可读目录名。
pub fn encode_cwd(cwd: &Path) -> String {
    if let Some(home) = crate::paths::home_dir()
        && let Ok(relative) = cwd.strip_prefix(home)
    {
        return format!("-{}", encode_path(relative));
    }
    #[cfg(unix)]
    if let Ok(relative) = cwd.strip_prefix("/tmp") {
        return format!("-tmp-{}", encode_path(relative));
    }
    format!("--{}--", encode_path(cwd))
}

#[cfg(windows)]
fn encode_path(path: &Path) -> String {
    let mut encoded = String::new();
    for character in path.to_string_lossy().chars() {
        match character {
            '/' | '\\' => encoded.push('-'),
            ':' => encoded.push_str("%3A"),
            // canonicalize 产生的 Windows 扩展路径前缀含有不能写入目录名的问号。
            '?' => encoded.push_str("%3F"),
            '%' => encoded.push_str("%25"),
            '-' => encoded.push_str("%2D"),
            character => encoded.push(character),
        }
    }
    encoded
}

#[cfg(not(windows))]
fn encode_path(path: &Path) -> String {
    path.to_string_lossy().replace('/', "-")
}

fn timestamp_name(at_ms: u64) -> String {
    let seconds = at_ms / 1000;
    let millis = at_ms % 1000;
    let days = (seconds / 86_400) as i64;
    let seconds_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}-{millis:03}Z",
        seconds_of_day / 3600,
        (seconds_of_day / 60) % 60,
        seconds_of_day % 60
    )
}

pub(crate) fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod bench_tests;
#[cfg(test)]
mod tests;
