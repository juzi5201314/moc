//! 基于操作系统文件系统监听维护的常驻增量工作区文件索引。
//!
//! 为活跃工作区按规范化 `cwd` 缓存相对路径列表 `(相对路径, 是否目录)`：
//! - 首次访问执行单飞 `ignore::WalkBuilder` 扫描并启动后台监听任务；
//! - 监听到的增删改与重命名事件在防抖窗口内合并，按现有 `.gitignore`、隐藏项与不跟随符号链接规则增量更新；
//! - 遇到 `.gitignore`/`.ignore` 变更或事件队列溢出时回退到单次单飞全量重建；
//! - 当监听注册失败（如 Linux `ENOSPC` / 达到 watch 上限）或处于受限文件系统时自动降级为短 TTL 缓存；
//! - 空闲工作区超时或进程 `shutdown` 时注销监听句柄、退出后台任务并释放内存。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::attach::WALK_ENTRY_LIMIT;

/// 默认事件防抖窗口：合并短时间内的批量写入/切换分支事件。
const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(80);
/// 监听器不可用或降级时的短 TTL 缓存有效期。
const DEFAULT_FALLBACK_TTL: Duration = Duration::from_secs(5);
/// 有界监听事件通道容量；溢出时触发单次单飞全量重建，防止内存膨胀。
const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 512;
/// Linux 等按目录注册 `NonRecursive` 监听时的目录数安全上限，避免耗尽系统 `inotify` 句柄。
const DEFAULT_MAX_WATCHED_DIRS: usize = 4096;

/// 工作区索引的可配置参数（测试可覆盖以加速防抖与降级验证）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct WorkspaceIndexConfig {
    pub debounce_window: Duration,
    pub fallback_ttl: Duration,
    pub event_channel_capacity: usize,
    pub max_watched_dirs: usize,
    #[cfg(test)]
    pub force_watcher_failure: bool,
}

impl Default for WorkspaceIndexConfig {
    fn default() -> Self {
        Self {
            debounce_window: DEFAULT_DEBOUNCE_WINDOW,
            fallback_ttl: DEFAULT_FALLBACK_TTL,
            event_channel_capacity: DEFAULT_EVENT_CHANNEL_CAPACITY,
            max_watched_dirs: DEFAULT_MAX_WATCHED_DIRS,
            #[cfg(test)]
            force_watcher_failure: false,
        }
    }
}

/// 进程级工作区文件索引管理器，挂载在 `CoreInner` 中按规范化 `cwd` 复用。
pub(crate) struct WorkspaceFileIndex {
    workspaces: Mutex<HashMap<PathBuf, Arc<WorkspaceEntry>>>,
    shutdown: CancellationToken,
    config: WorkspaceIndexConfig,
}

#[derive(Debug, Clone, Copy)]
enum IndexMode {
    /// 尚未完成首次扫描。
    Uninitialized,
    /// 操作系统文件监听活跃中，查询直接读内存快照。
    Watching,
    /// 监听不可用或已降级，按短 TTL 缓存提供服务。
    TtlFallback { expires_at: Instant },
}

struct WorkspaceState {
    entries: BTreeMap<String, bool>,
    matcher: WorkspaceIgnoreMatcher,
    mode: IndexMode,
}

/// 不可变工作区路径快照：`(相对路径, 是否目录)`。
pub(crate) type EntrySnapshot = Arc<Vec<(String, bool)>>;

struct WorkspaceEntry {
    root: PathBuf,
    /// 供 `@` 补全无锁/极短读锁读取的不可变路径快照。
    snapshot: RwLock<Option<EntrySnapshot>>,
    /// 内部可变索引与忽略规则，仅由单飞扫描与单工作区后台任务更新。
    state: Mutex<WorkspaceState>,
    /// 单飞扫描与重建互斥锁，防止并发冷扫描或重叠重建。
    scan_lock: tokio::sync::Mutex<()>,
    /// 最近访问时间，供空闲回收判断。
    last_used: Mutex<Instant>,
    /// 该工作区专属停止令牌（`CoreInner::shutdown` 的子令牌）。
    stop: CancellationToken,
    /// 后台监听任务句柄。
    watcher_task: Mutex<Option<JoinHandle<()>>>,
    /// 全量扫描次数（用于诊断与单测验证）。
    scan_count: AtomicU64,
}

impl WorkspaceEntry {
    fn new(root: PathBuf, stop: CancellationToken) -> Self {
        Self {
            root,
            snapshot: RwLock::new(None),
            state: Mutex::new(WorkspaceState {
                entries: BTreeMap::new(),
                matcher: WorkspaceIgnoreMatcher::empty(),
                mode: IndexMode::Uninitialized,
            }),
            scan_lock: tokio::sync::Mutex::new(()),
            last_used: Mutex::new(Instant::now()),
            stop,
            watcher_task: Mutex::new(None),
            scan_count: AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        *self.last_used.lock() = Instant::now();
    }

    fn publish_snapshot(&self, entries: &BTreeMap<String, bool>) -> Arc<Vec<(String, bool)>> {
        let snapshot = Arc::new(
            entries
                .iter()
                .map(|(path, is_dir)| (path.clone(), *is_dir))
                .collect::<Vec<_>>(),
        );
        *self.snapshot.write() = Some(Arc::clone(&snapshot));
        snapshot
    }

    fn stop_watcher(&self) -> Option<JoinHandle<()>> {
        self.stop.cancel();
        self.watcher_task.lock().take()
    }
}

impl WorkspaceFileIndex {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self::with_config(shutdown, WorkspaceIndexConfig::default())
    }

    pub(crate) fn with_config(shutdown: CancellationToken, config: WorkspaceIndexConfig) -> Self {
        Self {
            workspaces: Mutex::new(HashMap::new()),
            shutdown,
            config,
        }
    }

    /// 规范化工作区路径作为索引键。
    pub(crate) fn canonical_key(cwd: &Path) -> PathBuf {
        std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
    }

    /// 获取指定工作区当前的文件条目快照。
    ///
    /// 首次访问时执行单飞全量扫描并尝试注册 OS 文件监听；后续调用直接返回内存快照。
    /// 若监听器不可用则按短 TTL 降级并在过期后单飞重扫，绝不向上报错。
    pub(crate) async fn entries(&self, cwd: &Path) -> Arc<Vec<(String, bool)>> {
        let key = Self::canonical_key(cwd);
        let entry = self.get_or_create(&key);
        entry.touch();

        if let Some(snapshot) = self.cached_snapshot_if_fresh(&entry) {
            return snapshot;
        }

        // 单飞初始化 / TTL 过期重扫。
        let _guard = entry.scan_lock.lock().await;
        if let Some(snapshot) = self.cached_snapshot_if_fresh(&entry) {
            return snapshot;
        }

        let root = entry.root.clone();
        let scan = tokio::task::spawn_blocking(move || full_scan(&root))
            .await
            .unwrap_or_else(|_| ScanOutput::empty());
        entry.scan_count.fetch_add(1, Ordering::AcqRel);

        let watched_dirs = scan.watched_dirs;
        let mut state = entry.state.lock();
        state.entries = scan.entries;
        state.matcher = scan.matcher;
        let snapshot = entry.publish_snapshot(&state.entries);
        let watcher_already_running = entry.watcher_task.lock().is_some();
        if !watcher_already_running {
            match self.try_start_watcher(Arc::clone(&entry), watched_dirs) {
                Ok(handle) => {
                    *entry.watcher_task.lock() = Some(handle);
                    state.mode = IndexMode::Watching;
                }
                Err(reason) => {
                    tracing::debug!(
                        cwd = %entry.root.display(),
                        %reason,
                        "工作区文件监听不可用，降级为短 TTL 缓存"
                    );
                    state.mode = IndexMode::TtlFallback {
                        expires_at: Instant::now() + self.config.fallback_ttl,
                    };
                }
            }
        } else {
            state.mode = IndexMode::Watching;
        }
        snapshot
    }

    fn get_or_create(&self, key: &Path) -> Arc<WorkspaceEntry> {
        let mut map = self.workspaces.lock();
        if let Some(existing) = map.get(key) {
            return Arc::clone(existing);
        }
        let entry = Arc::new(WorkspaceEntry::new(
            key.to_path_buf(),
            self.shutdown.child_token(),
        ));
        map.insert(key.to_path_buf(), Arc::clone(&entry));
        entry
    }

    fn cached_snapshot_if_fresh(&self, entry: &WorkspaceEntry) -> Option<Arc<Vec<(String, bool)>>> {
        let mode = entry.state.lock().mode;
        match mode {
            IndexMode::Watching => entry.snapshot.read().clone(),
            IndexMode::TtlFallback { expires_at } if Instant::now() < expires_at => {
                entry.snapshot.read().clone()
            }
            IndexMode::Uninitialized | IndexMode::TtlFallback { .. } => None,
        }
    }

    fn try_start_watcher(
        &self,
        entry: Arc<WorkspaceEntry>,
        initial_dirs: Vec<PathBuf>,
    ) -> Result<JoinHandle<()>, String> {
        #[cfg(test)]
        if self.config.force_watcher_failure {
            return Err("forced watcher failure for test".into());
        }

        if self.shutdown.is_cancelled() || entry.stop.is_cancelled() {
            return Err("workspace index shutting down".into());
        }
        if !entry.root.is_dir() {
            return Err("workspace root is not a directory".into());
        }

        let (tx, rx) = mpsc::channel::<Event>(self.config.event_channel_capacity);
        let overflow_flag = Arc::new(AtomicBool::new(false));
        let overflow_notify = Arc::new(Notify::new());

        let tx_cb = tx;
        let overflow_flag_cb = Arc::clone(&overflow_flag);
        let overflow_notify_cb = Arc::clone(&overflow_notify);

        let mut watcher: RecommendedWatcher =
            notify::recommended_watcher(move |result: notify::Result<Event>| match result {
                Ok(event) => {
                    if event.need_rescan() {
                        overflow_flag_cb.store(true, Ordering::Release);
                        overflow_notify_cb.notify_one();
                        return;
                    }
                    match tx_cb.try_send(event) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            overflow_flag_cb.store(true, Ordering::Release);
                            overflow_notify_cb.notify_one();
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {}
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "工作区文件监听收到错误事件，标记全量重建");
                    overflow_flag_cb.store(true, Ordering::Release);
                    overflow_notify_cb.notify_one();
                }
            })
            .map_err(|error| error.to_string())?;

        let watched_set = register_initial_watches(
            &mut watcher,
            &entry.root,
            &initial_dirs,
            self.config.max_watched_dirs,
        )?;

        let config = self.config;
        let handle = tokio::spawn(run_watcher_loop(
            entry,
            watcher,
            watched_set,
            rx,
            overflow_flag,
            overflow_notify,
            config,
        ));
        Ok(handle)
    }

    /// 回收指定的一批空闲工作区，注销 OS 监听句柄并释放内存。
    pub(crate) fn evict(&self, cwds: &[PathBuf]) {
        if cwds.is_empty() {
            return;
        }
        let mut removed = Vec::new();
        {
            let mut map = self.workspaces.lock();
            for cwd in cwds {
                if let Some(entry) = map.remove(cwd) {
                    removed.push(entry);
                }
            }
        }
        for entry in removed {
            let _ = entry.stop_watcher();
        }
    }

    /// 回收超过 `max_idle` 未被访问的工作区，返回回收数量（供空闲维护与测试使用）。
    #[allow(dead_code)]
    pub(crate) fn evict_idle(&self, max_idle: Duration) -> usize {
        let now = Instant::now();
        let mut removed = Vec::new();
        {
            let mut map = self.workspaces.lock();
            let stale: Vec<PathBuf> = map
                .iter()
                .filter_map(|(cwd, entry)| {
                    let last = *entry.last_used.lock();
                    (now.saturating_duration_since(last) >= max_idle).then(|| cwd.clone())
                })
                .collect();
            for cwd in stale {
                if let Some(entry) = map.remove(&cwd) {
                    removed.push(entry);
                }
            }
        }
        let count = removed.len();
        for entry in removed {
            let _ = entry.stop_watcher();
        }
        count
    }

    /// 优雅停机：取消全部工作区监听器并等待所有后台监听任务退出。
    pub(crate) async fn shutdown(&self) {
        self.shutdown.cancel();
        let entries: Vec<Arc<WorkspaceEntry>> = {
            let mut map = self.workspaces.lock();
            map.drain().map(|(_, entry)| entry).collect()
        };
        for entry in entries {
            if let Some(handle) = entry.stop_watcher() {
                let _ = handle.await;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn active_workspace_count(&self) -> usize {
        self.workspaces.lock().len()
    }

    #[cfg(test)]
    pub(crate) fn scan_count(&self, cwd: &Path) -> u64 {
        let key = Self::canonical_key(cwd);
        self.workspaces
            .lock()
            .get(&key)
            .map_or(0, |entry| entry.scan_count.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub(crate) fn is_watching(&self, cwd: &Path) -> bool {
        let key = Self::canonical_key(cwd);
        self.workspaces
            .lock()
            .get(&key)
            .is_some_and(|entry| matches!(entry.state.lock().mode, IndexMode::Watching))
    }
}

/// 按平台策略注册初始目录监听：
/// - macOS (`FSEvents`) 与 Windows (`ReadDirectoryChangesW`) 仅对根路径注册单个递归句柄，
///   不向忽略子目录分配独立 OS watch，事件侧严格过滤忽略/隐藏/符号链接路径；
/// - Linux 等平台（`inotify`）仅对根目录与非忽略、非隐藏、非符号链接目录逐一注册 `NonRecursive`，
///   绝不为 `target/`、`node_modules/`、`.git/` 等忽略目录注册监听。
fn register_initial_watches(
    watcher: &mut RecommendedWatcher,
    root: &Path,
    initial_dirs: &[PathBuf],
    max_watched_dirs: usize,
) -> Result<HashSet<PathBuf>, String> {
    let mut watched = HashSet::new();
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|error| error.to_string())?;
        watched.insert(root.to_path_buf());
        return Ok(watched);
    }

    // 根目录 + 所有非忽略子目录均以 NonRecursive 注册。
    if initial_dirs.len() + 1 > max_watched_dirs {
        return Err(format!(
            "watched directory count {} exceeds limit {max_watched_dirs}",
            initial_dirs.len() + 1
        ));
    }
    watcher
        .watch(root, RecursiveMode::NonRecursive)
        .map_err(|error| error.to_string())?;
    watched.insert(root.to_path_buf());

    for dir in initial_dirs {
        if watched.contains(dir) {
            continue;
        }
        match watcher.watch(dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                watched.insert(dir.clone());
            }
            Err(error) => {
                if is_watch_limit_error(&error) {
                    return Err(error.to_string());
                }
                // 扫描与注册之间的竞态删除直接忽略，不中断其余目录监听。
                if dir.exists() {
                    return Err(error.to_string());
                }
            }
        }
    }
    Ok(watched)
}

fn is_watch_limit_error(error: &notify::Error) -> bool {
    matches!(error.kind, notify::ErrorKind::MaxFilesWatch)
        || matches!(
            &error.kind,
            notify::ErrorKind::Io(io_err) if io_err.raw_os_error() == Some(libc_enospc())
        )
}

#[cfg(unix)]
const fn libc_enospc() -> i32 {
    libc::ENOSPC
}

#[cfg(not(unix))]
const fn libc_enospc() -> i32 {
    28
}

/// 单个工作区的后台防抖与增量维护循环。
async fn run_watcher_loop(
    entry: Arc<WorkspaceEntry>,
    mut watcher: RecommendedWatcher,
    mut watched_dirs: HashSet<PathBuf>,
    mut rx: mpsc::Receiver<Event>,
    overflow_flag: Arc<AtomicBool>,
    overflow_notify: Arc<Notify>,
    config: WorkspaceIndexConfig,
) {
    let mut pending_paths: HashSet<PathBuf> = HashSet::new();
    let mut needs_rebuild = false;
    let debounce_sleep = tokio::time::sleep(config.debounce_window);
    tokio::pin!(debounce_sleep);
    let mut debounce_armed = false;

    loop {
        tokio::select! {
            biased;
            _ = entry.stop.cancelled() => {
                break;
            }
            _ = overflow_notify.notified() => {
                if overflow_flag.swap(false, Ordering::AcqRel) {
                    needs_rebuild = true;
                    // 排空积压事件，避免下一轮继续消费过期路径。
                    while rx.try_recv().is_ok() {}
                    pending_paths.clear();
                    debounce_sleep.as_mut().reset(tokio::time::Instant::now() + config.debounce_window);
                    debounce_armed = true;
                }
            }
            maybe_event = rx.recv() => {
                let Some(event) = maybe_event else {
                    break;
                };
                if classify_event(&entry.root, &event, &mut pending_paths) {
                    needs_rebuild = true;
                    pending_paths.clear();
                }
                if needs_rebuild || !pending_paths.is_empty() {
                    debounce_sleep.as_mut().reset(tokio::time::Instant::now() + config.debounce_window);
                    debounce_armed = true;
                }
            }
            _ = &mut debounce_sleep, if debounce_armed => {
                debounce_armed = false;
                if overflow_flag.swap(false, Ordering::AcqRel) {
                    needs_rebuild = true;
                    while rx.try_recv().is_ok() {}
                    pending_paths.clear();
                }
                if needs_rebuild {
                    needs_rebuild = false;
                    pending_paths.clear();
                    if !perform_rebuild(&entry, &mut watcher, &mut watched_dirs, config).await {
                        // 重建过程中注册监听达到上限或失败，切换至短 TTL 降级并退出监听循环。
                        degrade_to_ttl(&entry, config.fallback_ttl);
                        break;
                    }
                } else if !pending_paths.is_empty() {
                    let batch: Vec<PathBuf> = pending_paths.drain().collect();
                    let outcome = apply_incremental_batch(&entry, &mut watcher, &mut watched_dirs, batch, config).await;
                    match outcome {
                        BatchOutcome::Applied => {}
                        BatchOutcome::NeedsRebuild => {
                            if !perform_rebuild(&entry, &mut watcher, &mut watched_dirs, config).await {
                                degrade_to_ttl(&entry, config.fallback_ttl);
                                break;
                            }
                        }
                        BatchOutcome::DegradeToTtl => {
                            degrade_to_ttl(&entry, config.fallback_ttl);
                            break;
                        }
                    }
                }
            }
        }
    }

    drop(watcher);
}

fn degrade_to_ttl(entry: &WorkspaceEntry, fallback_ttl: Duration) {
    let mut state = entry.state.lock();
    state.mode = IndexMode::TtlFallback {
        expires_at: Instant::now() + fallback_ttl,
    };
    entry.watcher_task.lock().take();
}

/// 分类单个 `notify::Event`：若涉及 `.gitignore`/`.ignore`/`.git/info/exclude` 或 `.git` 根变更，返回 `true` 触发全量重建。
fn classify_event(root: &Path, event: &Event, pending: &mut HashSet<PathBuf>) -> bool {
    if event.need_rescan() {
        return true;
    }
    // 纯访问/元数据读取事件（Access）不改变目录结构，直接忽略。
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    for path in &event.paths {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        if is_ignore_rule_path(rel) {
            return true;
        }
        // `.git/` 内部其余文件（如 index、objects）不影响忽略规则，直接跳过；
        // 仅 `.git` 本身被创建或删除（例如 `git init`）时触发重建以切换 require_git 状态。
        if is_git_root_dir(rel) {
            return true;
        }
        if has_hidden_component(rel) {
            continue;
        }
        pending.insert(path.clone());
    }
    false
}

fn is_ignore_rule_path(rel: &Path) -> bool {
    if let Some(name) = rel.file_name().and_then(|n| n.to_str())
        && (name == ".gitignore" || name == ".ignore")
    {
        return true;
    }
    let mut comps = rel.components().filter_map(|c| c.as_os_str().to_str());
    matches!(
        (comps.next(), comps.next(), comps.next(), comps.next()),
        (Some(".git"), Some("info"), Some("exclude"), None)
    )
}

fn is_git_root_dir(rel: &Path) -> bool {
    let mut comps = rel.components();
    matches!(
        (comps.next(), comps.next()),
        (Some(comp), None) if comp.as_os_str() == ".git"
    )
}

fn has_hidden_component(rel: &Path) -> bool {
    rel.components().any(|comp| {
        comp.as_os_str()
            .to_str()
            .is_some_and(|name| name.starts_with('.'))
    })
}

enum BatchOutcome {
    Applied,
    NeedsRebuild,
    DegradeToTtl,
}

async fn apply_incremental_batch(
    entry: &Arc<WorkspaceEntry>,
    watcher: &mut RecommendedWatcher,
    watched_dirs: &mut HashSet<PathBuf>,
    batch: Vec<PathBuf>,
    config: WorkspaceIndexConfig,
) -> BatchOutcome {
    let root = entry.root.clone();
    let matcher = entry.state.lock().matcher.clone();
    let existing_dirs: HashSet<PathBuf> = watched_dirs.clone();

    // 在阻塞线程对防抖批次执行 stat 校验与新增子目录局部遍历，避免阻塞 Tokio 执行器。
    let plan = tokio::task::spawn_blocking(move || {
        reconcile_paths(&root, &matcher, &existing_dirs, batch)
    })
    .await;

    let Ok(plan) = plan else {
        return BatchOutcome::NeedsRebuild;
    };
    if plan.needs_rebuild {
        return BatchOutcome::NeedsRebuild;
    }

    // 在 Linux 等 NonRecursive 模式下同步增删目录监听。
    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        for removed in &plan.dirs_to_unwatch {
            if watched_dirs.remove(removed) {
                let _ = watcher.unwatch(removed);
            }
        }
        for dir in &plan.dirs_to_watch {
            if watched_dirs.contains(dir) {
                continue;
            }
            if watched_dirs.len() >= config.max_watched_dirs {
                tracing::debug!(
                    cwd = %entry.root.display(),
                    limit = config.max_watched_dirs,
                    "增量监听目录数超过上限，降级为短 TTL 缓存"
                );
                return BatchOutcome::DegradeToTtl;
            }
            match watcher.watch(dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    watched_dirs.insert(dir.clone());
                }
                Err(error) => {
                    if is_watch_limit_error(&error) {
                        tracing::debug!(
                            cwd = %entry.root.display(),
                            %error,
                            "增量注册文件监听达到系统上限，降级为短 TTL 缓存"
                        );
                        return BatchOutcome::DegradeToTtl;
                    }
                    if dir.exists() {
                        return BatchOutcome::DegradeToTtl;
                    }
                }
            }
        }
    }

    let mut state = entry.state.lock();
    let mut changed = false;

    for rel in plan.removals {
        if remove_entry_and_descendants(&mut state.entries, &rel) {
            changed = true;
        }
    }
    for (rel, is_dir) in plan.upserts {
        if let Some(existing) = state.entries.get_mut(&rel) {
            if *existing != is_dir {
                *existing = is_dir;
                changed = true;
            }
        } else if state.entries.len() < WALK_ENTRY_LIMIT {
            state.entries.insert(rel, is_dir);
            changed = true;
        }
    }

    if changed {
        entry.publish_snapshot(&state.entries);
    }
    BatchOutcome::Applied
}

struct ReconcilePlan {
    removals: Vec<String>,
    upserts: Vec<(String, bool)>,
    dirs_to_watch: Vec<PathBuf>,
    dirs_to_unwatch: Vec<PathBuf>,
    needs_rebuild: bool,
}

fn reconcile_paths(
    root: &Path,
    matcher: &WorkspaceIgnoreMatcher,
    watched_dirs: &HashSet<PathBuf>,
    batch: Vec<PathBuf>,
) -> ReconcilePlan {
    let mut plan = ReconcilePlan {
        removals: Vec::new(),
        upserts: Vec::new(),
        dirs_to_watch: Vec::new(),
        dirs_to_unwatch: Vec::new(),
        needs_rebuild: false,
    };

    for abs_path in batch {
        let Ok(rel_path) = abs_path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel_path.to_string_lossy().into_owned();
        if rel_str.is_empty() || has_hidden_component(rel_path) {
            continue;
        }

        let meta = match std::fs::symlink_metadata(&abs_path) {
            Ok(meta) => meta,
            Err(_) => {
                // 路径已不存在（删除或重命名源路径）。
                plan.removals.push(rel_str);
                for dir in watched_dirs {
                    if dir == &abs_path || dir.starts_with(&abs_path) {
                        plan.dirs_to_unwatch.push(dir.clone());
                    }
                }
                continue;
            }
        };

        // 任何中间祖先为符号链接时直接拒绝（严格遵守 follow_links(false)）。
        if has_symlink_ancestor(root, &abs_path) {
            plan.removals.push(rel_str);
            continue;
        }

        let file_type = meta.file_type();
        let is_dir = file_type.is_dir();

        if matcher.is_ignored(root, &abs_path, is_dir) {
            plan.removals.push(rel_str);
            continue;
        }

        plan.upserts.push((rel_str, is_dir));

        // 若为新建的非忽略、非符号链接目录，局部扫描其子树并补充目录监听。
        if is_dir && !file_type.is_symlink() {
            if !watched_dirs.contains(&abs_path) {
                plan.dirs_to_watch.push(abs_path.clone());
            }
            let walker = ignore::WalkBuilder::new(&abs_path)
                .sort_by_file_name(|a, b| a.cmp(b))
                .build();
            let mut sub_count = 0usize;
            for item in walker.flatten() {
                if item.depth() == 0 {
                    continue;
                }
                let child_abs = item.path();
                let Ok(child_rel) = child_abs.strip_prefix(root) else {
                    continue;
                };
                if is_ignore_rule_path(child_rel) {
                    plan.needs_rebuild = true;
                    return plan;
                }
                let child_ft = item.file_type();
                let child_is_dir = child_ft.is_some_and(|ft| ft.is_dir());
                let child_is_symlink = child_ft.is_some_and(|ft| ft.is_symlink());
                if matcher.is_ignored(root, child_abs, child_is_dir) {
                    continue;
                }
                let child_str = child_rel.to_string_lossy().into_owned();
                if child_str.is_empty() {
                    continue;
                }
                plan.upserts.push((child_str, child_is_dir));
                if child_is_dir && !child_is_symlink && !watched_dirs.contains(child_abs) {
                    plan.dirs_to_watch.push(child_abs.to_path_buf());
                }
                sub_count += 1;
                if sub_count >= WALK_ENTRY_LIMIT {
                    break;
                }
            }
        }
    }

    plan
}

fn has_symlink_ancestor(root: &Path, abs_path: &Path) -> bool {
    let mut current = abs_path.parent();
    while let Some(dir) = current {
        if dir == root {
            return false;
        }
        if std::fs::symlink_metadata(dir)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return true;
        }
        current = dir.parent();
    }
    false
}

fn remove_entry_and_descendants(entries: &mut BTreeMap<String, bool>, rel: &str) -> bool {
    let mut removed = entries.remove(rel).is_some();
    let prefix = format!("{rel}{}", std::path::MAIN_SEPARATOR);
    let descendants: Vec<String> = entries
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .map(|(key, _)| key.clone())
        .collect();
    for key in descendants {
        entries.remove(&key);
        removed = true;
    }
    removed
}

/// 单飞后台全量重建，并同步更新目录监听集合。返回 `false` 表示监听注册失败需降级。
async fn perform_rebuild(
    entry: &Arc<WorkspaceEntry>,
    watcher: &mut RecommendedWatcher,
    watched_dirs: &mut HashSet<PathBuf>,
    config: WorkspaceIndexConfig,
) -> bool {
    let _guard = entry.scan_lock.lock().await;
    let root = entry.root.clone();
    let scan = match tokio::task::spawn_blocking(move || full_scan(&root)).await {
        Ok(scan) => scan,
        Err(_) => return false,
    };
    entry.scan_count.fetch_add(1, Ordering::AcqRel);

    if !cfg!(any(target_os = "macos", target_os = "windows")) {
        let mut desired: HashSet<PathBuf> = scan.watched_dirs.into_iter().collect();
        desired.insert(entry.root.clone());

        if desired.len() > config.max_watched_dirs {
            return false;
        }

        let stale: Vec<PathBuf> = watched_dirs.difference(&desired).cloned().collect();
        for dir in stale {
            watched_dirs.remove(&dir);
            let _ = watcher.unwatch(&dir);
        }
        let added: Vec<PathBuf> = desired.difference(watched_dirs).cloned().collect();
        for dir in added {
            match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    watched_dirs.insert(dir);
                }
                Err(error) => {
                    if is_watch_limit_error(&error) || dir.exists() {
                        return false;
                    }
                }
            }
        }
    }

    let mut state = entry.state.lock();
    state.entries = scan.entries;
    state.matcher = scan.matcher;
    entry.publish_snapshot(&state.entries);
    true
}

struct ScanOutput {
    entries: BTreeMap<String, bool>,
    watched_dirs: Vec<PathBuf>,
    matcher: WorkspaceIgnoreMatcher,
}

impl ScanOutput {
    fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
            watched_dirs: Vec::new(),
            matcher: WorkspaceIgnoreMatcher::empty(),
        }
    }
}

/// 执行与 `attach::workspace_entries` 规则一致的全量扫描，并收集非忽略目录与忽略匹配器。
fn full_scan(root: &Path) -> ScanOutput {
    let mut entries = BTreeMap::new();
    let mut watched_dirs = Vec::new();
    let mut ignore_dirs = Vec::new();

    if root.is_dir() {
        ignore_dirs.push(root.to_path_buf());
    }

    let walker = ignore::WalkBuilder::new(root)
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    for item in walker.flatten() {
        if item.depth() == 0 {
            continue;
        }
        let Some(name) = item.path().strip_prefix(root).ok().and_then(|path| {
            let text = path.to_string_lossy();
            (!text.is_empty()).then(|| text.into_owned())
        }) else {
            continue;
        };
        let file_type = item.file_type();
        let is_dir = file_type.is_some_and(|kind| kind.is_dir());
        let is_symlink = file_type.is_some_and(|kind| kind.is_symlink());
        if is_dir && !is_symlink {
            let dir_path = item.path().to_path_buf();
            watched_dirs.push(dir_path.clone());
            ignore_dirs.push(dir_path);
        }
        entries.insert(name, is_dir);
        if entries.len() >= WALK_ENTRY_LIMIT {
            break;
        }
    }

    let matcher = WorkspaceIgnoreMatcher::build(root, &ignore_dirs);
    ScanOutput {
        entries,
        watched_dirs,
        matcher,
    }
}

/// 工作区忽略规则匹配器：与 `ignore::WalkBuilder` 默认语义保持一致
/// （`require_git(true)`、`.gitignore`、`.ignore`、`.git/info/exclude` 与全局 gitignore）。
#[derive(Clone)]
struct WorkspaceIgnoreMatcher {
    git_root: Option<PathBuf>,
    dir_matchers: Arc<HashMap<PathBuf, Gitignore>>,
    exclude: Option<Arc<Gitignore>>,
    global: Option<Arc<Gitignore>>,
}

impl WorkspaceIgnoreMatcher {
    fn empty() -> Self {
        Self {
            git_root: None,
            dir_matchers: Arc::new(HashMap::new()),
            exclude: None,
            global: None,
        }
    }

    fn build(root: &Path, scanned_dirs: &[PathBuf]) -> Self {
        let git_root = find_git_root(root);
        let git_enabled = git_root.is_some();

        let mut dir_matchers = HashMap::new();
        // 包含 root 到 git_root 之间的祖先目录，使上级 `.gitignore` 同样生效。
        let mut candidate_dirs: HashSet<PathBuf> = scanned_dirs.iter().cloned().collect();
        if let Some(ref gr) = git_root {
            let mut cur = Some(root);
            while let Some(dir) = cur {
                candidate_dirs.insert(dir.to_path_buf());
                if dir == gr {
                    break;
                }
                cur = dir.parent();
            }
        }

        for dir in candidate_dirs {
            let mut builder = GitignoreBuilder::new(&dir);
            let mut has_rules = false;
            if git_enabled {
                let gitignore = dir.join(".gitignore");
                if gitignore.is_file() {
                    let _ = builder.add(&gitignore);
                    has_rules = true;
                }
            }
            let dot_ignore = dir.join(".ignore");
            if dot_ignore.is_file() {
                let _ = builder.add(&dot_ignore);
                has_rules = true;
            }
            if has_rules && let Ok(gi) = builder.build() {
                dir_matchers.insert(dir, gi);
            }
        }

        let exclude = git_root.as_ref().and_then(|gr| {
            let exclude_path = gr.join(".git").join("info").join("exclude");
            if !exclude_path.is_file() {
                return None;
            }
            let mut builder = GitignoreBuilder::new(gr);
            let _ = builder.add(&exclude_path);
            builder.build().ok().map(Arc::new)
        });

        let global = if git_enabled {
            let (gi, _) = Gitignore::global();
            (!gi.is_empty()).then(|| Arc::new(gi))
        } else {
            None
        };

        Self {
            git_root,
            dir_matchers: Arc::new(dir_matchers),
            exclude,
            global,
        }
    }

    /// 检查 `abs_path` 或其位于 `root` 内的任意祖先目录是否被忽略。
    fn is_ignored(&self, root: &Path, abs_path: &Path, is_dir: bool) -> bool {
        let Ok(rel) = abs_path.strip_prefix(root) else {
            return true;
        };
        let mut current = root.to_path_buf();
        let components: Vec<_> = rel.components().collect();
        for (idx, comp) in components.iter().enumerate() {
            current.push(comp);
            let current_is_dir = if idx + 1 == components.len() {
                is_dir
            } else {
                true
            };
            if self.matches_single(root, &current, current_is_dir) {
                return true;
            }
        }
        false
    }

    fn matches_single(&self, root: &Path, path: &Path, is_dir: bool) -> bool {
        let stop_at = self.git_root.as_deref().unwrap_or(root);
        let mut dir = path.parent();
        while let Some(d) = dir {
            if let Some(gi) = self.dir_matchers.get(d) {
                match gi.matched(path, is_dir) {
                    ignore::Match::Ignore(_) => return true,
                    ignore::Match::Whitelist(_) => return false,
                    ignore::Match::None => {}
                }
            }
            if d == stop_at {
                break;
            }
            dir = d.parent();
        }
        if let Some(ref exclude) = self.exclude {
            match exclude.matched(path, is_dir) {
                ignore::Match::Ignore(_) => return true,
                ignore::Match::Whitelist(_) => return false,
                ignore::Match::None => {}
            }
        }
        if let Some(ref global) = self.global {
            match global.matched(path, is_dir) {
                ignore::Match::Ignore(_) => return true,
                ignore::Match::Whitelist(_) => return false,
                ignore::Match::None => {}
            }
        }
        false
    }
}

fn find_git_root(root: &Path) -> Option<PathBuf> {
    let mut cur = Some(root);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn test_config() -> WorkspaceIndexConfig {
        WorkspaceIndexConfig {
            debounce_window: Duration::from_millis(40),
            fallback_ttl: Duration::from_millis(120),
            event_channel_capacity: 64,
            max_watched_dirs: 256,
            force_watcher_failure: false,
        }
    }

    async fn wait_until<F>(timeout: Duration, mut predicate: F) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        predicate()
    }

    #[tokio::test]
    async fn repeated_queries_reuse_index_and_incremental_events_update_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(dir.path().join(".gitignore"), "ignored.txt\ntarget/\n").unwrap();
        fs::create_dir_all(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("target/out.bin"), "bin").unwrap();

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), test_config());
        let first = index.entries(dir.path()).await;
        assert!(first.iter().any(|(p, d)| p == "src/main.rs" && !*d));
        assert!(!first.iter().any(|(p, _)| p.contains("target")));
        assert_eq!(index.scan_count(dir.path()), 1);

        // 连续查询不再触发全盘扫描。
        let second = index.entries(dir.path()).await;
        assert_eq!(index.scan_count(dir.path()), 1);
        assert_eq!(first.as_ref(), second.as_ref());

        // 若当前平台支持监听，验证新增、重命名、删除与忽略过滤均通过增量维护生效。
        if index.is_watching(dir.path()) {
            fs::write(dir.path().join("src/added.rs"), "// new").unwrap();
            fs::write(dir.path().join("ignored.txt"), "secret").unwrap();
            fs::write(dir.path().join("target/new_bin"), "bin").unwrap();

            let found = wait_until(Duration::from_secs(3), || {
                let snap = index
                    .workspaces
                    .lock()
                    .get(&WorkspaceFileIndex::canonical_key(dir.path()))
                    .and_then(|e| e.snapshot.read().clone());
                snap.is_some_and(|s| s.iter().any(|(p, _)| p == "src/added.rs"))
            })
            .await;
            assert!(found, "新增文件应在防抖后进入索引");
            let after_add = index.entries(dir.path()).await;
            assert!(!after_add.iter().any(|(p, _)| p == "ignored.txt"));
            assert!(!after_add.iter().any(|(p, _)| p.contains("target")));
            assert_eq!(index.scan_count(dir.path()), 1, "增量更新不应触发全量重扫");

            // 重命名文件
            fs::rename(
                dir.path().join("src/added.rs"),
                dir.path().join("src/renamed.rs"),
            )
            .unwrap();
            let renamed = wait_until(Duration::from_secs(3), || {
                let snap = index
                    .workspaces
                    .lock()
                    .get(&WorkspaceFileIndex::canonical_key(dir.path()))
                    .and_then(|e| e.snapshot.read().clone());
                snap.is_some_and(|s| {
                    s.iter().any(|(p, _)| p == "src/renamed.rs")
                        && !s.iter().any(|(p, _)| p == "src/added.rs")
                })
            })
            .await;
            assert!(renamed, "重命名文件应在防抖后更新索引");

            // 删除文件
            fs::remove_file(dir.path().join("src/renamed.rs")).unwrap();
            let deleted = wait_until(Duration::from_secs(3), || {
                let snap = index
                    .workspaces
                    .lock()
                    .get(&WorkspaceFileIndex::canonical_key(dir.path()))
                    .and_then(|e| e.snapshot.read().clone());
                snap.is_some_and(|s| !s.iter().any(|(p, _)| p == "src/renamed.rs"))
            })
            .await;
            assert!(deleted, "删除文件应在防抖后从索引移除");
        }

        index.shutdown().await;
        assert_eq!(index.active_workspace_count(), 0);
    }

    #[tokio::test]
    async fn gitignore_change_triggers_single_flight_rebuild() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".gitignore"), "secret.txt\n").unwrap();
        fs::write(dir.path().join("secret.txt"), "s").unwrap();
        fs::write(dir.path().join("keep.txt"), "k").unwrap();

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), test_config());
        let initial = index.entries(dir.path()).await;
        assert!(!initial.iter().any(|(p, _)| p == "secret.txt"));
        assert!(initial.iter().any(|(p, _)| p == "keep.txt"));

        if index.is_watching(dir.path()) {
            // 修改 .gitignore 取消忽略 secret.txt，应触发重建并恢复索引一致性。
            fs::write(dir.path().join(".gitignore"), "").unwrap();
            let rebuilt = wait_until(Duration::from_secs(3), || {
                let snap = index
                    .workspaces
                    .lock()
                    .get(&WorkspaceFileIndex::canonical_key(dir.path()))
                    .and_then(|e| e.snapshot.read().clone());
                snap.is_some_and(|s| s.iter().any(|(p, _)| p == "secret.txt"))
            })
            .await;
            assert!(rebuilt, ".gitignore 变更应触发单飞重建");
            assert!(index.scan_count(dir.path()) >= 2);
        }

        index.shutdown().await;
    }

    #[tokio::test]
    async fn watcher_failure_degrades_to_ttl_fallback_without_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.rs"), "").unwrap();

        let mut cfg = test_config();
        cfg.force_watcher_failure = true;
        cfg.fallback_ttl = Duration::from_millis(60);

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), cfg);
        let first = index.entries(dir.path()).await;
        assert!(first.iter().any(|(p, _)| p == "a.rs"));
        assert!(!index.is_watching(dir.path()));
        assert_eq!(index.scan_count(dir.path()), 1);

        // TTL 内命中缓存，不重扫。
        let cached = index.entries(dir.path()).await;
        assert_eq!(index.scan_count(dir.path()), 1);
        assert_eq!(first.as_ref(), cached.as_ref());

        // TTL 过期后写入新文件并重扫，正常感知新文件。
        fs::write(dir.path().join("b.rs"), "").unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let refreshed = index.entries(dir.path()).await;
        assert!(refreshed.iter().any(|(p, _)| p == "b.rs"));
        assert_eq!(index.scan_count(dir.path()), 2);

        index.shutdown().await;
    }

    #[tokio::test]
    async fn idle_eviction_releases_workspace_and_watcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("a.rs"), "").unwrap();

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), test_config());
        let _ = index.entries(dir.path()).await;
        assert_eq!(index.active_workspace_count(), 1);

        tokio::time::sleep(Duration::from_millis(30)).await;
        let evicted = index.evict_idle(Duration::from_millis(15));
        assert_eq!(evicted, 1);
        assert_eq!(index.active_workspace_count(), 0);

        index.shutdown().await;
    }

    #[tokio::test]
    async fn event_overflow_triggers_single_flight_rebuild_and_watch_limit_degrades() {
        // 1. 极小通道容量模拟批量事件溢出，验证单飞重建后所有新文件均被索引。
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        let mut overflow_cfg = test_config();
        overflow_cfg.event_channel_capacity = 2;
        overflow_cfg.debounce_window = Duration::from_millis(60);

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), overflow_cfg);
        let _ = index.entries(dir.path()).await;
        if index.is_watching(dir.path()) {
            for i in 0..24 {
                fs::write(dir.path().join(format!("burst_{i:02}.rs")), "").unwrap();
            }
            let synced = wait_until(Duration::from_secs(3), || {
                let snap = index
                    .workspaces
                    .lock()
                    .get(&WorkspaceFileIndex::canonical_key(dir.path()))
                    .and_then(|e| e.snapshot.read().clone());
                snap.is_some_and(|s| s.iter().any(|(p, _)| p == "burst_23.rs"))
            })
            .await;
            assert!(synced, "事件队列溢出后应通过单飞重建恢复索引一致性");
        }
        index.shutdown().await;

        // 2. Linux 等按目录监听平台超过 max_watched_dirs 上限时自动降级为 TTL 缓存且不报错。
        let limit_dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(limit_dir.path().join("a")).unwrap();
        fs::create_dir_all(limit_dir.path().join("b")).unwrap();
        fs::write(limit_dir.path().join("a/x.rs"), "").unwrap();

        let mut limit_cfg = test_config();
        limit_cfg.max_watched_dirs = 1;
        let limited = WorkspaceFileIndex::with_config(CancellationToken::new(), limit_cfg);
        let entries = limited.entries(limit_dir.path()).await;
        assert!(entries.iter().any(|(p, _)| p == "a/x.rs"));
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(!limited.is_watching(limit_dir.path()));
        }
        limited.shutdown().await;
    }
}
