//! 每个活跃工作区只有一个任务负责扫描、监听和发布 `@` 补全快照。
//! 文件增删使用与遍历相同的忽略规则，目录或规则变化时重新扫描并换掉整组监听。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ignore::IncrementalIgnore;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::Mutex;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::attach::{WALK_ENTRY_LIMIT, workspace_walk};

#[derive(Clone, Copy)]
struct WorkspaceIndexConfig {
    debounce_window: Duration,
    fallback_ttl: Duration,
    max_pending_paths: usize,
    max_watched_dirs: usize,
    #[cfg(test)]
    force_watcher_failure: bool,
}

impl Default for WorkspaceIndexConfig {
    fn default() -> Self {
        Self {
            debounce_window: Duration::from_millis(80),
            fallback_ttl: Duration::from_secs(5),
            max_pending_paths: 512,
            max_watched_dirs: 4096,
            #[cfg(test)]
            force_watcher_failure: false,
        }
    }
}

// 索引与快照共享路径，批量更新只复制引用，不重复分配所有路径字符串。
type Entries = Arc<Vec<(Arc<str>, bool)>>;

struct Snapshot {
    entries: Entries,
    expires_at: Option<Instant>,
    #[cfg(test)]
    scans: usize,
}

struct Workspace {
    snapshot: watch::Receiver<Option<Snapshot>>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

pub(crate) struct WorkspaceFileIndex {
    workspaces: Mutex<HashMap<PathBuf, Workspace>>,
    shutdown: CancellationToken,
    config: WorkspaceIndexConfig,
}

impl WorkspaceFileIndex {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self::with_config(shutdown, WorkspaceIndexConfig::default())
    }

    fn with_config(shutdown: CancellationToken, config: WorkspaceIndexConfig) -> Self {
        Self {
            workspaces: Mutex::new(HashMap::new()),
            shutdown,
            config,
        }
    }

    /// 调用方与工作区空闲回收共用规范化后的路径键。首次请求取消不影响其余等待者。
    pub(crate) async fn entries(&self, root: &Path) -> Entries {
        let mut pending = 'lookup: {
            let mut workspaces = self.workspaces.lock();
            if self.shutdown.is_cancelled() {
                return Entries::default();
            }
            let workspace = workspaces.get(root);
            if let Some(workspace) = workspace {
                let snapshot = workspace.snapshot.borrow();
                match snapshot.as_ref() {
                    Some(current) if current.expires_at.is_none_or(|end| Instant::now() < end) => {
                        return current.entries.clone();
                    }
                    None if !workspace.task.is_finished() => {
                        break 'lookup workspace.snapshot.clone();
                    }
                    _ => {}
                }
            }
            let (tx, rx) = watch::channel(None);
            let stop = self.shutdown.child_token();
            let worker = Worker {
                root: root.to_path_buf(),
                config: self.config,
                stop: stop.clone(),
                tx,
                inbox: Arc::default(),
                index: None,
                #[cfg(test)]
                scans: workspace
                    .and_then(|w| w.snapshot.borrow().as_ref().map(|s| s.scans))
                    .unwrap_or(0),
            };
            let task = moc_shared::task::spawn(worker.run());
            workspaces.insert(
                root.to_path_buf(),
                Workspace {
                    snapshot: rx.clone(),
                    stop,
                    task,
                },
            );
            rx
        };
        let _ = pending.changed().await;
        pending
            .borrow()
            .as_ref()
            .map(|s| s.entries.clone())
            .unwrap_or_default()
    }

    pub(crate) fn evict(&self, cwds: &[PathBuf]) {
        let mut workspaces = self.workspaces.lock();
        for cwd in cwds {
            if let Some(workspace) = workspaces.remove(cwd) {
                workspace.stop.cancel();
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.shutdown.cancel();
        let workspaces = std::mem::take(&mut *self.workspaces.lock());
        for workspace in workspaces.into_values() {
            let _ = workspace.task.await;
        }
    }
}

impl Drop for WorkspaceFileIndex {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// 按路径去重后再唤醒维护任务。路径数达到容量后仅记一次重建请求。
#[derive(Default)]
struct Batch {
    paths: HashSet<PathBuf>,
    rebuild: bool,
}

#[derive(Default)]
struct Inbox {
    pending: Mutex<Batch>,
    ready: Notify,
}

impl Inbox {
    fn record(
        &self,
        result: notify::Result<Event>,
        capacity: usize,
        info: Option<&Path>,
        visible: Option<&HashSet<PathBuf>>,
    ) {
        // Linux 遍历目录本身就产生 IN_OPEN，必须在计入容量之前排除。
        if let Ok(event) = &result
            && matches!(event.kind, EventKind::Access(_))
            && !event.need_rescan()
        {
            return;
        }
        let mut pending = self.pending.lock();
        if pending.rebuild {
            return;
        }
        let was_empty = pending.paths.is_empty();
        match result {
            Ok(event) if !event.need_rescan() => {
                for path in event.paths {
                    let name = path.file_name().and_then(|s| s.to_str());
                    if info.is_some_and(|dir| {
                        path == dir || (path.parent() == Some(dir) && name == Some("exclude"))
                    }) {
                        pending.rebuild = true;
                        break;
                    }
                    // 递归监听也会收到已排除子树内的事件，不能让它们挤占批次或触发重扫。
                    if let Some(dirs) = visible
                        && let Some(parent) = path.parent()
                        && !dirs.contains(parent)
                        && !dirs.contains(&path)
                    {
                        continue;
                    }
                    if matches!(name, Some(".ignore" | ".gitignore" | ".git")) {
                        pending.rebuild = true;
                        break;
                    }
                    // 普通文件的内容写入不改变补全路径。忽略 .git 内部与规则无关的活动。
                    if matches!(
                        event.kind,
                        EventKind::Modify(notify::event::ModifyKind::Data(_))
                    ) || path.components().any(|c| c.as_os_str() == ".git")
                    {
                        continue;
                    }
                    pending.paths.insert(path);
                    if pending.paths.len() > capacity {
                        pending.rebuild = true;
                        break;
                    }
                }
            }
            _ => pending.rebuild = true,
        }
        if was_empty && (pending.rebuild || !pending.paths.is_empty()) {
            self.ready.notify_one();
        }
    }

    async fn next(&self, window: Duration) -> Batch {
        self.ready.notified().await;
        // 用首次事件开启固定窗口，持续写入也不会让更新无限延期。
        tokio::time::sleep(window).await;
        std::mem::take(&mut *self.pending.lock())
    }
}

// macOS、Windows 在根目录递归监听，Linux 等平台只为扫描到的目录分配监听。
const RECURSIVE: bool = cfg!(any(target_os = "macos", target_os = "windows"));

struct Watches {
    watcher: RecommendedWatcher,
    remaining: usize,
    visible: Arc<OnceLock<HashSet<PathBuf>>>,
}

impl Watches {
    fn start(root: &Path, inbox: Arc<Inbox>, config: WorkspaceIndexConfig) -> notify::Result<Self> {
        #[cfg(test)]
        if config.force_watcher_failure {
            return Err(notify::Error::generic("模拟监听注册失败"));
        }

        let git = crate::service::git_ignore_paths(root);
        let info = git.as_ref().map(|(_, info)| info.clone());
        let visible = Arc::new(OnceLock::new());
        let dirs = visible.clone();
        let watcher = notify::recommended_watcher(move |result| {
            inbox.record(
                result,
                config.max_pending_paths,
                info.as_deref(),
                dirs.get(),
            );
        })?;
        let mut watches = Self {
            watcher,
            remaining: config.max_watched_dirs,
            visible,
        };
        watches.add(
            root,
            if RECURSIVE {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            },
        )?;
        if let Some((repo, info)) = git {
            // 从仓库子目录启动时，上层规则仍参与匹配。只监听目录本身，不递归进入兄弟项目。
            for dir in root
                .ancestors()
                .skip(1)
                .take_while(|dir| dir.starts_with(&repo))
            {
                watches.add(dir, RecursiveMode::NonRecursive)?;
            }
            // exclude 经常通过原子替换写入，监听其父目录才能在替换后继续收到事件。
            if !(RECURSIVE && info.starts_with(root)) {
                let parent = info.parent().expect("Git info 的父目录");
                if parent.is_dir() {
                    watches.add(parent, RecursiveMode::NonRecursive)?;
                    if info.is_dir() {
                        watches.add(&info, RecursiveMode::NonRecursive)?;
                    }
                }
            }
        }
        Ok(watches)
    }

    fn add(&mut self, dir: &Path, mode: RecursiveMode) -> notify::Result<()> {
        if self.remaining == 0 {
            return Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch));
        }
        self.watcher.watch(dir, mode)?;
        self.remaining -= 1;
        Ok(())
    }
}

struct Index {
    entries: BTreeMap<Arc<str>, bool>,
    matcher: IncrementalIgnore,
    watches: Option<Watches>,
}

impl Index {
    fn scan(
        root: &Path,
        inbox: Arc<Inbox>,
        config: WorkspaceIndexConfig,
        stop: &CancellationToken,
    ) -> Self {
        let mut watches = Watches::start(root, inbox, config);
        let mut entries = BTreeMap::new();
        let builder = workspace_walk(root);
        for item in builder.build().flatten() {
            if stop.is_cancelled() {
                break;
            }
            if item.depth() == 0 {
                continue;
            }
            let Ok(rel) = item.path().strip_prefix(root) else {
                continue;
            };
            let is_dir = item.file_type().is_some_and(|kind| kind.is_dir());
            if is_dir
                && !RECURSIVE
                && let Ok(active) = &mut watches
                && let Err(err) = active.add(item.path(), RecursiveMode::NonRecursive)
            {
                watches = Err(err);
            }
            entries.insert(Arc::from(rel.to_string_lossy().as_ref()), is_dir);
            if entries.len() >= WALK_ENTRY_LIMIT {
                break;
            }
        }
        if let Err(error) = &watches {
            tracing::debug!(cwd = %root.display(), %error, "工作区文件监听不可用，按短 TTL 缓存");
        }
        if RECURSIVE && let Ok(active) = &watches {
            let mut visible: HashSet<_> = root.ancestors().map(Path::to_owned).collect();
            for (rel, is_dir) in &entries {
                if *is_dir {
                    visible.insert(root.join(&**rel));
                }
            }
            let _ = active.visible.set(visible);
        }
        Self {
            entries,
            matcher: builder
                .build_matchers()
                .pop()
                .expect("工作区只有一个根目录"),
            watches: watches.ok(),
        }
    }

    /// 只对已遍历目录的直接子文件增删做增量处理。目录即使同名也可能换了 inode。
    fn update(&mut self, paths: HashSet<PathBuf>) -> Update {
        let mut changed = false;
        for path in paths {
            let Ok(rel) = path.strip_prefix(self.matcher.root()) else {
                continue;
            };
            let name = rel.to_string_lossy();
            if name.is_empty() || self.entries.get(name.as_ref()) == Some(&true) {
                return Update::Rebuild;
            }
            if let Some(parent) = rel.parent()
                && !parent.as_os_str().is_empty()
                && self.entries.get(parent.to_string_lossy().as_ref()) != Some(&true)
            {
                continue;
            }
            let exists = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {
                    if !self.matcher.matched(rel, true).is_ignore() {
                        return Update::Rebuild;
                    }
                    false
                }
                Ok(_) => !self.matcher.matched(rel, false).is_ignore(),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => return Update::Rebuild,
            };
            if exists == self.entries.contains_key(name.as_ref()) {
                continue;
            }
            // 达到遍历上限后，增删可能改变按遍历顺序截取的前缀。
            if self.entries.len() == WALK_ENTRY_LIMIT || rel.to_str().is_none() {
                return Update::Rebuild;
            }
            if exists {
                self.entries.insert(Arc::from(name.as_ref()), false);
            } else {
                self.entries.remove(name.as_ref());
            }
            changed = true;
        }
        if changed {
            Update::Publish
        } else {
            Update::Unchanged
        }
    }
}

enum Update {
    Rebuild,
    Publish,
    Unchanged,
}

struct Worker {
    root: PathBuf,
    config: WorkspaceIndexConfig,
    stop: CancellationToken,
    tx: watch::Sender<Option<Snapshot>>,
    inbox: Arc<Inbox>,
    index: Option<Index>,
    #[cfg(test)]
    scans: usize,
}

impl Worker {
    async fn run(mut self) {
        let mut batch = Batch::default();
        while !self.stop.is_cancelled() {
            let Ok(Some(worker)) =
                moc_shared::task::spawn_blocking(move || self.apply(batch)).await
            else {
                return;
            };
            self = worker;
            batch = tokio::select! {
                _ = self.stop.cancelled() => return,
                batch = self.inbox.next(self.config.debounce_window) => batch,
            };
        }
    }

    fn apply(mut self, batch: Batch) -> Option<Self> {
        let update = match &mut self.index {
            Some(index) if !batch.rebuild => index.update(batch.paths),
            _ => Update::Rebuild,
        };
        match update {
            Update::Unchanged => return Some(self),
            Update::Publish => {}
            Update::Rebuild => {
                // 同路径可能指向新目录。销毁旧监听后按当前目录树重新注册。
                self.index = None;
                self.index = Some(Index::scan(
                    &self.root,
                    self.inbox.clone(),
                    self.config,
                    &self.stop,
                ));
                #[cfg(test)]
                {
                    self.scans += 1;
                }
            }
        }
        let index = self.index.as_ref().expect("首次发布前已扫描");
        let watching = index.watches.is_some();
        self.tx.send_replace(Some(Snapshot {
            entries: Arc::new(
                index
                    .entries
                    .iter()
                    .map(|(path, dir)| (path.clone(), *dir))
                    .collect(),
            ),
            expires_at: (!watching).then(|| Instant::now() + self.config.fallback_ttl),
            #[cfg(test)]
            scans: self.scans,
        }));
        watching.then_some(self)
    }
}

#[cfg(test)]
impl WorkspaceFileIndex {
    fn active_workspace_count(&self) -> usize {
        self.workspaces.lock().len()
    }

    fn scan_count(&self, cwd: &Path) -> usize {
        self.workspaces.lock()[cwd]
            .snapshot
            .borrow()
            .as_ref()
            .unwrap()
            .scans
    }

    fn is_watching(&self, cwd: &Path) -> bool {
        self.workspaces.lock()[cwd]
            .snapshot
            .borrow()
            .as_ref()
            .unwrap()
            .expires_at
            .is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn test_config() -> WorkspaceIndexConfig {
        WorkspaceIndexConfig {
            debounce_window: Duration::from_millis(40),
            fallback_ttl: Duration::from_millis(120),
            max_pending_paths: 64,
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

    fn contains(index: &WorkspaceFileIndex, root: &Path, path: &str) -> bool {
        index.workspaces.lock()[root]
            .snapshot
            .borrow()
            .as_ref()
            .is_some_and(|snapshot| {
                snapshot
                    .entries
                    .iter()
                    .any(|(p, _)| Path::new(p.as_ref()) == Path::new(path))
            })
    }

    #[tokio::test]
    async fn replacing_directory_refreshes_children_and_watches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/old.rs"), "").unwrap();
        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), test_config());
        let _ = index.entries(root).await;
        assert!(contains(&index, root, "src/old.rs"));
        assert!(index.is_watching(root));

        fs::rename(root.join("src"), root.join(".old")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::write(root.join("src/new.rs"), "").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || {
                contains(&index, root, "src/new.rs") && !contains(&index, root, "src/old.rs")
            })
            .await
        );
        fs::write(root.join("src/later.rs"), "").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || contains(
                &index,
                root,
                "src/later.rs"
            ))
            .await
        );
        index.shutdown().await;
    }

    #[tokio::test]
    async fn incremental_filter_and_git_exclude_agree_with_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir_all(root.join("src/target")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::write(root.join(".ignore"), "*.tmp\nnode_modules/\n").unwrap();
        fs::write(root.join("src/.gitignore"), "!visible.tmp\n").unwrap();
        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), test_config());
        let _ = index.entries(root).await;
        assert!(index.is_watching(root));
        assert!(contains(&index, root, "src/target"));
        assert!(!contains(&index, root, "node_modules"));

        fs::write(root.join("src/visible.tmp"), "").unwrap();
        fs::write(root.join("src/keep.rs"), "").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || contains(
                &index,
                root,
                "src/keep.rs"
            ))
            .await
        );
        assert!(!contains(&index, root, "src/visible.tmp"));
        assert_eq!(index.scan_count(root), 1);
        fs::write(root.join(".git/info/exclude"), "*.rs\n").unwrap();
        assert!(
            wait_until(Duration::from_secs(3), || !contains(
                &index,
                root,
                "src/keep.rs"
            ))
            .await
        );
        index.shutdown().await;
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
        assert!(
            first
                .iter()
                .any(|(p, d)| Path::new(p.as_ref()) == Path::new("src/main.rs") && !*d)
        );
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
                contains(&index, dir.path(), "src/added.rs")
            })
            .await;
            assert!(found, "新增文件应在防抖后进入索引");
            let after_add = index.entries(dir.path()).await;
            assert!(!contains(&index, dir.path(), "ignored.txt"));
            assert!(!after_add.iter().any(|(p, _)| p.contains("target")));
            assert_eq!(index.scan_count(dir.path()), 1, "增量更新不应触发全量重扫");

            // 重命名文件
            fs::rename(
                dir.path().join("src/added.rs"),
                dir.path().join("src/renamed.rs"),
            )
            .unwrap();
            let renamed = wait_until(Duration::from_secs(3), || {
                contains(&index, dir.path(), "src/renamed.rs")
                    && !contains(&index, dir.path(), "src/added.rs")
            })
            .await;
            assert!(renamed, "重命名文件应在防抖后更新索引");

            // 删除文件
            fs::remove_file(dir.path().join("src/renamed.rs")).unwrap();
            let deleted = wait_until(Duration::from_secs(3), || {
                !contains(&index, dir.path(), "src/renamed.rs")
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
        assert!(!initial.iter().any(|(p, _)| p.as_ref() == "secret.txt"));
        assert!(initial.iter().any(|(p, _)| p.as_ref() == "keep.txt"));

        if index.is_watching(dir.path()) {
            // 修改 .gitignore 取消忽略 secret.txt，应触发重建并恢复索引一致性。
            fs::write(dir.path().join(".gitignore"), "").unwrap();
            let rebuilt = wait_until(Duration::from_secs(3), || {
                contains(&index, dir.path(), "secret.txt")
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
        assert!(first.iter().any(|(p, _)| p.as_ref() == "a.rs"));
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
        assert!(refreshed.iter().any(|(p, _)| p.as_ref() == "b.rs"));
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

        let mut snapshot = index.workspaces.lock()[dir.path()].snapshot.clone();
        snapshot.borrow_and_update();
        index.evict(&[dir.path().to_path_buf()]);
        assert_eq!(index.active_workspace_count(), 0);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), snapshot.changed())
                .await
                .expect("监听任务应退出")
                .is_err()
        );

        index.shutdown().await;
    }

    #[test]
    fn read_events_and_duplicate_paths_do_not_exhaust_batch_capacity() {
        let inbox = Inbox::default();
        for path in ["foo", "bar", "baz"] {
            let open = Event::new(EventKind::Access(notify::event::AccessKind::Any));
            inbox.record(Ok(open.add_path(path.into())), 1, None, None);
        }
        assert!(inbox.pending.lock().paths.is_empty());
        let create = |path: &str| {
            Event::new(EventKind::Create(notify::event::CreateKind::File)).add_path(path.into())
        };
        inbox.record(Ok(create("a")), 1, None, None);
        inbox.record(Ok(create("a")), 1, None, None);
        assert!(!inbox.pending.lock().rebuild);
        inbox.record(Ok(create("b")), 1, None, None);
        assert!(inbox.pending.lock().rebuild);
    }

    #[tokio::test]
    async fn event_overflow_triggers_single_flight_rebuild_and_watch_limit_degrades() {
        // 1. 极小批次容量模拟批量事件溢出，验证单飞重建后所有新文件均被索引。
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        let mut overflow_cfg = test_config();
        overflow_cfg.max_pending_paths = 2;
        overflow_cfg.debounce_window = Duration::from_millis(60);

        let index = WorkspaceFileIndex::with_config(CancellationToken::new(), overflow_cfg);
        let _ = index.entries(dir.path()).await;
        if index.is_watching(dir.path()) {
            for i in 0..24 {
                fs::write(dir.path().join(format!("burst_{i:02}.rs")), "").unwrap();
            }
            let synced = wait_until(Duration::from_secs(3), || {
                (0..24).all(|i| contains(&index, dir.path(), &format!("burst_{i:02}.rs")))
            })
            .await;
            assert!(synced, "事件队列溢出后应通过单飞重建恢复索引一致性");
            assert!(index.scan_count(dir.path()) >= 2);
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
        assert!(
            entries
                .iter()
                .any(|(p, _)| Path::new(p.as_ref()) == Path::new("a/x.rs"))
        );
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(!limited.is_watching(limit_dir.path()));
        }
        limited.shutdown().await;
    }
}
