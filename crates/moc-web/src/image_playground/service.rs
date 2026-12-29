//! Image Playground 领域服务层：负责配置与索引的内存 `Arc` 快照缓存、单飞冷加载、
//! 写穿透持久化、目录切换失效以及生成任务的并发与取消协调。
//!
//! 锁序与并发约束（对齐 `moc-core` 的 `SessionTable`）：
//! - 同步锁（`RwLock` / `std::sync::Mutex`）仅在微秒级指针读写、弱引用门控登记或原子替换
//!   临界区内持有，绝不跨越阻塞磁盘 I/O 或 `.await`。
//! - 所有变更操作在 `write_lock` 下串行执行：基于当前快照克隆修改并写穿透落盘，
//!   仅在落盘成功后原子替换内存 `Arc` 快照；落盘失败绝不污染已提交快照。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, Weak};

use moc_i18n::t;
use tokio_util::sync::CancellationToken;

use super::config::{self, PlaygroundConfig};
use super::store::{self, PlaygroundIndex, PlaygroundTurn, StoredImage};

/// 领域服务层结构化错误，由 HTTP 适配层映射为对应状态码。
#[derive(Debug)]
pub(crate) enum ServiceError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}

/// 索引变更闭包返回值：区分无变更与需要写穿透提交。
pub(crate) enum MutationOutcome<R> {
    /// 目标不存在或无需落盘，保持现有内存快照不变。
    Unchanged(R),
    /// 已修改索引，需要原子落盘并替换内存快照；可选在落盘成功后清理磁盘文件。
    Commit {
        result: R,
        trash_paths: Vec<PathBuf>,
        remove_paths: Vec<PathBuf>,
    },
}

/// 生成请求在写锁内完成会话与参考图校验后的启动上下文。
pub(crate) struct GenerationStart {
    pub(crate) config: PlaygroundConfig,
    pub(crate) storage_dir: PathBuf,
    pub(crate) ref_records: Vec<(String, String, String, PathBuf)>,
    pub(crate) flight: FlightGuard,
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct ServiceTestHooks {
    pub(crate) config_load_count: AtomicUsize,
    pub(crate) index_load_count: AtomicUsize,
    pub(crate) index_load_gate:
        std::sync::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) fail_next_save_index: AtomicBool,
}

type CachedConfig = Arc<(PlaygroundConfig, PathBuf)>;
type CachedConfigEntry = (PathBuf, CachedConfig);
type CachedIndexEntry = (PathBuf, Arc<PlaygroundIndex>);

struct ServiceInner {
    write_lock: tokio::sync::Mutex<()>,
    /// 缓存 `(config_home, Arc<(PlaygroundConfig, resolved_storage_dir)>)`。
    config_cache: RwLock<Option<CachedConfigEntry>>,
    /// 配置冷加载单飞门控；弱引用避免空闲时常驻锁对象。
    config_loading: std::sync::Mutex<Weak<tokio::sync::Mutex<()>>>,
    /// 缓存 `(storage_dir, Arc<PlaygroundIndex>)`。
    index_cache: RwLock<Option<CachedIndexEntry>>,
    /// 目录索引冷加载单飞门控（按 `storage_dir` 隔离，对齐 `SessionTable::loading`）。
    index_loading: std::sync::Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>,
    flights: std::sync::Mutex<HashMap<String, (u64, CancellationToken)>>,
    next_flight_id: AtomicU64,
    #[cfg(test)]
    test_hooks: ServiceTestHooks,
}

impl Default for ServiceInner {
    fn default() -> Self {
        Self {
            write_lock: tokio::sync::Mutex::new(()),
            config_cache: RwLock::new(None),
            config_loading: std::sync::Mutex::new(Weak::new()),
            index_cache: RwLock::new(None),
            index_loading: std::sync::Mutex::new(HashMap::new()),
            flights: std::sync::Mutex::new(HashMap::new()),
            next_flight_id: AtomicU64::new(0),
            #[cfg(test)]
            test_hooks: ServiceTestHooks::default(),
        }
    }
}

/// 进程内 Image Playground 领域服务。
#[derive(Clone, Default)]
pub struct ImagePlaygroundService {
    inner: Arc<ServiceInner>,
}

/// 单个生成请求的在途租约：Drop 时按精确 ID 自动释放槽位，防止提前返回或任务中止时泄漏。
pub(crate) struct FlightGuard {
    service: ImagePlaygroundService,
    session_id: String,
    flight_id: u64,
    pub(crate) cancel: CancellationToken,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.service.clear_flight(&self.session_id, self.flight_id);
    }
}

impl ImagePlaygroundService {
    #[cfg(test)]
    pub(crate) fn test_hooks(&self) -> &ServiceTestHooks {
        &self.inner.test_hooks
    }

    /// 获取已缓存的 `(PlaygroundConfig, resolved_storage_dir)`；冷启动时单飞加载。
    pub(crate) async fn config_and_dir(
        &self,
        config_home: &Path,
    ) -> Result<Arc<(PlaygroundConfig, PathBuf)>, ServiceError> {
        {
            let guard = self
                .inner
                .config_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_home, pair)) = guard.as_ref()
                && cached_home == config_home
            {
                return Ok(Arc::clone(pair));
            }
        }
        self.load_config_cold(config_home).await
    }

    #[inline(never)]
    async fn load_config_cold(
        &self,
        config_home: &Path,
    ) -> Result<Arc<(PlaygroundConfig, PathBuf)>, ServiceError> {
        let gate = {
            let mut slot = self
                .inner
                .config_loading
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(gate) = slot.upgrade() {
                gate
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&gate);
                gate
            }
        };
        let _loading = gate.lock().await;
        {
            let guard = self
                .inner
                .config_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_home, pair)) = guard.as_ref()
                && cached_home == config_home
            {
                return Ok(Arc::clone(pair));
            }
        }

        #[cfg(test)]
        self.inner
            .test_hooks
            .config_load_count
            .fetch_add(1, Ordering::SeqCst);

        let home = config_home.to_path_buf();
        let pair = moc_shared::task::spawn_blocking(move || {
            let cfg = config::load(&home)?;
            let resolved = cfg.resolved_storage_dir(&home);
            Ok::<_, anyhow::Error>((cfg, resolved))
        })
        .await
        .map_err(|error| ServiceError::Internal(error.to_string()))?
        .map_err(|error| ServiceError::Internal(error.to_string()))?;

        let arc = Arc::new(pair);
        {
            let mut guard = self
                .inner
                .config_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some((config_home.to_path_buf(), Arc::clone(&arc)));
        }
        Ok(arc)
    }

    /// 获取解析后的本地存储目录（命中内存缓存时零磁盘读取）。
    pub(crate) async fn storage_dir(&self, config_home: &Path) -> Result<PathBuf, ServiceError> {
        self.config_and_dir(config_home)
            .await
            .map(|pair| pair.1.clone())
    }

    /// 获取当前目录的不可变索引 `Arc` 快照（命中缓存时零磁盘读取，冷启动单飞加载）。
    pub(crate) async fn index_snapshot(
        &self,
        config_home: &Path,
    ) -> Result<Arc<PlaygroundIndex>, ServiceError> {
        let dir = self.storage_dir(config_home).await?;
        self.index_snapshot_for_dir(&dir).await
    }

    /// 获取指定目录的不可变索引 `Arc` 快照。
    pub(crate) async fn index_snapshot_for_dir(
        &self,
        storage_dir: &Path,
    ) -> Result<Arc<PlaygroundIndex>, ServiceError> {
        {
            let guard = self
                .inner
                .index_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_dir, index)) = guard.as_ref()
                && cached_dir == storage_dir
            {
                return Ok(Arc::clone(index));
            }
        }
        self.load_index_cold(storage_dir).await
    }

    // 热命中路径不携带磁盘加载代码；冷路径通过 Weak<Mutex<()>> 实现单飞防击穿。
    #[inline(never)]
    async fn load_index_cold(
        &self,
        storage_dir: &Path,
    ) -> Result<Arc<PlaygroundIndex>, ServiceError> {
        let gate = {
            let mut loading = self
                .inner
                .index_loading
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            loading.retain(|_, gate| gate.strong_count() > 0);
            let slot = loading.entry(storage_dir.to_path_buf()).or_default();
            if let Some(gate) = slot.upgrade() {
                gate
            } else {
                let gate = Arc::new(tokio::sync::Mutex::new(()));
                *slot = Arc::downgrade(&gate);
                gate
            }
        };
        let _loading = gate.lock().await;
        {
            let guard = self
                .inner
                .index_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((cached_dir, index)) = guard.as_ref()
                && cached_dir == storage_dir
            {
                return Ok(Arc::clone(index));
            }
        }

        #[cfg(test)]
        {
            self.inner
                .test_hooks
                .index_load_count
                .fetch_add(1, Ordering::SeqCst);
            let gate = self
                .inner
                .test_hooks
                .index_load_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some((started, release)) = gate {
                started.notify_one();
                release.notified().await;
            }
        }

        let dir = storage_dir.to_path_buf();
        let loaded = moc_shared::task::spawn_blocking(move || store::load_index(&dir))
            .await
            .map_err(|error| ServiceError::Internal(error.to_string()))?
            .map_err(|error| ServiceError::Internal(error.to_string()))?;

        let arc = Arc::new(loaded);
        {
            let mut guard = self
                .inner
                .index_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some((storage_dir.to_path_buf(), Arc::clone(&arc)));
        }
        Ok(arc)
    }

    /// 按图片 ID 以 `O(1)` 复杂度从内存快照查找图片元数据。
    pub(crate) async fn get_image(
        &self,
        config_home: &Path,
        image_id: &str,
    ) -> Result<Option<StoredImage>, ServiceError> {
        let index = self.index_snapshot(config_home).await?;
        Ok(index.images.get(image_id).cloned())
    }

    /// 更新并持久化配置；若 `storage_dir` 发生变化，自动清空旧目录索引缓存以便下次单飞重载。
    pub(crate) async fn update_config(
        &self,
        config_home: &Path,
        mut next: PlaygroundConfig,
    ) -> Result<Arc<(PlaygroundConfig, PathBuf)>, ServiceError> {
        let _guard = self.inner.write_lock.lock().await;
        let home = config_home.to_path_buf();
        let (saved, resolved) = moc_shared::task::spawn_blocking(move || {
            next.validate()?;
            let resolved = next.resolved_storage_dir(&home);
            std::fs::create_dir_all(&resolved)?;
            let saved = config::save(&home, next)?;
            Ok::<_, anyhow::Error>((saved, resolved))
        })
        .await
        .map_err(|error| ServiceError::Internal(error.to_string()))?
        .map_err(|error| ServiceError::BadRequest(error.to_string()))?;

        let next_pair = Arc::new((saved, resolved.clone()));
        let dir_changed = {
            let mut cfg_guard = self
                .inner
                .config_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let prev_dir = cfg_guard.as_ref().map(|(_, pair)| pair.1.clone());
            *cfg_guard = Some((config_home.to_path_buf(), Arc::clone(&next_pair)));
            prev_dir.as_deref() != Some(resolved.as_path())
        };
        if dir_changed {
            let mut idx_guard = self
                .inner
                .index_cache
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *idx_guard = None;
        }
        Ok(next_pair)
    }

    /// 在 `write_lock` 下执行原子索引变更：写穿透持久化成功后替换内存快照，失败不污染缓存。
    pub(crate) async fn mutate_index<R, F>(
        &self,
        config_home: &Path,
        mutate: F,
    ) -> Result<R, ServiceError>
    where
        R: Send + 'static,
        F: FnOnce(
                &PlaygroundConfig,
                &Path,
                &mut PlaygroundIndex,
                &mut store::PendingFiles,
            ) -> Result<MutationOutcome<R>, ServiceError>
            + Send
            + 'static,
    {
        let _guard = self.inner.write_lock.lock().await;
        self.mutate_index_locked(config_home, mutate).await
    }

    async fn mutate_index_locked<R, F>(
        &self,
        config_home: &Path,
        mutate: F,
    ) -> Result<R, ServiceError>
    where
        R: Send + 'static,
        F: FnOnce(
                &PlaygroundConfig,
                &Path,
                &mut PlaygroundIndex,
                &mut store::PendingFiles,
            ) -> Result<MutationOutcome<R>, ServiceError>
            + Send
            + 'static,
    {
        let cfg_pair = self.config_and_dir(config_home).await?;
        let dir = cfg_pair.1.clone();
        let inner = Arc::clone(&self.inner);

        moc_shared::task::spawn_blocking(move || {
            let (writer, mut next_index) = store::edit_index(&dir)
                .map_err(|error| ServiceError::Internal(error.to_string()))?;
            let mut pending = store::PendingFiles::default();
            match mutate(&cfg_pair.0, &dir, &mut next_index, &mut pending)? {
                MutationOutcome::Unchanged(result) => Ok(result),
                MutationOutcome::Commit {
                    result,
                    trash_paths,
                    remove_paths,
                } => {
                    publish_index(&inner, writer, &next_index, pending)?;
                    let committed = Arc::new(next_index);
                    {
                        let mut guard =
                            inner.index_cache.write().unwrap_or_else(|e| e.into_inner());
                        *guard = Some((dir, committed));
                    }
                    for path in trash_paths {
                        store::trash_or_remove(&path);
                    }
                    for path in remove_paths {
                        let _ = std::fs::remove_file(&path);
                    }
                    Ok(result)
                }
            }
        })
        .await
        .map_err(|error| ServiceError::Internal(error.to_string()))?
    }

    /// 删除会话：先取消在途生成，再在写锁内二次取消并原子持久化与清理未收藏图片。
    pub(crate) async fn delete_session(
        &self,
        config_home: &Path,
        session_id: String,
        delete_unfavorited: bool,
    ) -> Result<Vec<String>, ServiceError> {
        self.cancel_session(&session_id);
        let _guard = self.inner.write_lock.lock().await;
        // 持锁期间再次取消，确保命中在拿锁前瞬间完成校验并注册的生成请求。
        self.cancel_session(&session_id);
        self.mutate_index_locked(config_home, move |_cfg, _dir, index, _pending| {
            let removed = index.remove_session(&session_id, delete_unfavorited);
            let mut removed_ids = Vec::with_capacity(removed.len());
            let mut trash_paths = Vec::with_capacity(removed.len());
            for (img_id, path) in removed {
                removed_ids.push(img_id);
                trash_paths.push(path);
            }
            Ok(MutationOutcome::Commit {
                result: removed_ids,
                trash_paths,
                remove_paths: Vec::new(),
            })
        })
        .await
    }

    /// 在写锁内原子校验会话存在、解析参考图元数据并注册取消令牌，消除与删除会话间的竞态窗口。
    pub(crate) async fn begin_generation(
        &self,
        config_home: &Path,
        session_id: &str,
        source_image_ids: &[String],
    ) -> Result<GenerationStart, ServiceError> {
        let _guard = self.inner.write_lock.lock().await;
        let cfg_pair = self.config_and_dir(config_home).await?;
        let index = self.index_snapshot_for_dir(&cfg_pair.1).await?;

        if !index.sessions.iter().any(|s| s.id == session_id) {
            return Err(ServiceError::NotFound(
                t!("web.playground.session_not_found").into_owned(),
            ));
        }
        let mut ref_records = Vec::new();
        for id in source_image_ids {
            if let Some(img) = index.images.get(id) {
                if img.format.eq_ignore_ascii_case("avif") {
                    return Err(ServiceError::BadRequest(
                        t!(
                            "web.playground.avif_ref_unsupported",
                            filename = img.filename
                        )
                        .into_owned(),
                    ));
                }
                ref_records.push((
                    id.clone(),
                    img.filename.clone(),
                    img.mime_type.clone(),
                    PathBuf::from(&img.file_path),
                ));
            }
        }
        let flight = self.register_flight(session_id);
        Ok(GenerationStart {
            config: cfg_pair.0.clone(),
            storage_dir: cfg_pair.1.clone(),
            ref_records,
            flight,
        })
    }

    /// 在写锁内提交生成轮次（成功带图或失败/取消空图）；若会话已被删除则丢弃暂存产物并返回 `None`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_generation_turn(
        &self,
        storage_dir: PathBuf,
        session_id: String,
        model_selector: String,
        now: u64,
        turn: PlaygroundTurn,
        all_encoded: Vec<StoredImage>,
        pending: store::PendingFiles,
        derived_title: String,
    ) -> Result<Option<String>, ServiceError> {
        let _guard = self.inner.write_lock.lock().await;
        let inner = Arc::clone(&self.inner);

        moc_shared::task::spawn_blocking(move || {
            let (writer, mut next_index) = store::edit_index(&storage_dir)
                .map_err(|error| ServiceError::Internal(error.to_string()))?;
            let Some(session) = next_index.sessions.iter_mut().find(|s| s.id == session_id) else {
                // 会话已被删除：pending 随作用域自动丢弃，不写入索引，避免留下孤立图片或上传。
                return Ok(None);
            };
            if session.turns.is_empty()
                && matches!(session.title.as_str(), "New session" | "新生成会话")
            {
                session.title = derived_title;
            }
            session.model = Some(model_selector);
            session.updated_at_ms = now;
            session.turns.push(turn);
            let session_title = session.title.clone();
            for img in all_encoded {
                next_index.images.insert(img.id.clone(), img);
            }
            publish_index(&inner, writer, &next_index, pending)?;
            let committed = Arc::new(next_index);
            {
                let mut guard = inner.index_cache.write().unwrap_or_else(|e| e.into_inner());
                *guard = Some((storage_dir, committed));
            }
            Ok(Some(session_title))
        })
        .await
        .map_err(|error| ServiceError::Internal(error.to_string()))?
    }

    pub(crate) fn active_count(&self) -> usize {
        self.inner
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    pub(crate) fn register_flight(&self, session_id: &str) -> FlightGuard {
        let flight_id = self.inner.next_flight_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = CancellationToken::new();
        let mut map = self.inner.flights.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, prev)) = map.insert(session_id.to_owned(), (flight_id, cancel.clone())) {
            prev.cancel();
        }
        FlightGuard {
            service: self.clone(),
            session_id: session_id.to_owned(),
            flight_id,
            cancel,
        }
    }

    pub(crate) fn clear_flight(&self, session_id: &str, flight_id: u64) {
        let mut map = self.inner.flights.lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(session_id)
            .is_some_and(|(current_id, _)| *current_id == flight_id)
        {
            map.remove(session_id);
        }
    }

    pub(crate) fn cancel_session(&self, session_id: &str) {
        if let Some((_, token)) = self
            .inner
            .flights
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id)
        {
            token.cancel();
        }
    }
}

fn publish_index(
    #[allow(unused_variables)] inner: &ServiceInner,
    writer: store::IndexWriter<'_>,
    index: &PlaygroundIndex,
    pending: store::PendingFiles,
) -> Result<(), ServiceError> {
    #[cfg(test)]
    if inner
        .test_hooks
        .fail_next_save_index
        .swap(false, Ordering::SeqCst)
    {
        return Err(ServiceError::Internal("injected save_index failure".into()));
    }
    writer
        .publish(index, pending)
        .map_err(|error| ServiceError::Internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use moc_llm::ImageGenParams;
    use moc_shared::coalescing_writer::CoalescingWriter;
    use tokio::sync::Notify;

    use super::*;
    use crate::image_playground::store::{ImageOrigin, PlaygroundSession};

    fn sample_image(id: &str, file_path: &Path) -> StoredImage {
        StoredImage {
            id: id.into(),
            origin: ImageOrigin::Generated,
            session_id: Some("s1".into()),
            turn_id: Some("t1".into()),
            created_at_ms: 1,
            model: Some("openai/gpt-image-1".into()),
            prompt: Some("cat".into()),
            revised_prompt: None,
            width: 64,
            height: 64,
            format: "png".into(),
            extension: "png".into(),
            mime_type: "image/png".into(),
            is_animated: false,
            size_bytes: 12,
            original_size_bytes: 12,
            original_format: "png".into(),
            file_path: file_path.to_string_lossy().into_owned(),
            filename: format!("{id}.png"),
        }
    }

    fn seed_storage_dir(dir: &Path, session_id: &str, image_id: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let img_path = dir.join(format!("{image_id}.png"));
        std::fs::write(&img_path, b"fake-png-data").unwrap();
        let index = PlaygroundIndex {
            version: 1,
            sessions: vec![PlaygroundSession {
                id: session_id.into(),
                title: format!("session-{session_id}"),
                created_at_ms: 1,
                updated_at_ms: 1,
                model: None,
                params: ImageGenParams::default(),
                turns: Vec::new(),
            }],
            images: BTreeMap::from([(image_id.into(), sample_image(image_id, &img_path))]),
            ..Default::default()
        };
        store::edit_index(dir).unwrap().0.save(&index).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cold_load_is_singleflight_and_steady_state_reads_hit_cache() {
        let home = tempfile::tempdir().unwrap();
        let storage_dir = home.path().join("image-playground");
        seed_storage_dir(&storage_dir, "s1", "img-1");

        let service = ImagePlaygroundService::default();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        *service.test_hooks().index_load_gate.lock().unwrap() =
            Some((Arc::clone(&started), Arc::clone(&release)));

        let mut handles = Vec::new();
        for _ in 0..16 {
            let svc = service.clone();
            let home_path = home.path().to_path_buf();
            handles.push(tokio::spawn(async move {
                svc.index_snapshot(&home_path).await.expect("索引加载成功")
            }));
        }

        started.notified().await;
        release.notify_one();

        for handle in handles {
            let snap = handle.await.unwrap();
            assert!(snap.images.contains_key("img-1"));
        }

        assert_eq!(
            service
                .test_hooks()
                .config_load_count
                .load(Ordering::SeqCst),
            1,
            "并发冷加载仅应读取一次配置文件"
        );
        assert_eq!(
            service.test_hooks().index_load_count.load(Ordering::SeqCst),
            1,
            "并发冷加载同一目录仅应触发一次磁盘解析"
        );

        // 稳态连续 100 次图片查询与列表快照读取均应直接命中内存缓存，零次额外读盘。
        for _ in 0..100 {
            let img = service
                .get_image(home.path(), "img-1")
                .await
                .unwrap()
                .expect("应找到图片");
            assert_eq!(img.id, "img-1");
            let snap = service.index_snapshot(home.path()).await.unwrap();
            assert_eq!(snap.sessions.len(), 1);
        }

        assert_eq!(
            service
                .test_hooks()
                .config_load_count
                .load(Ordering::SeqCst),
            1,
            "稳态读取不得重复加载配置"
        );
        assert_eq!(
            service.test_hooks().index_load_count.load(Ordering::SeqCst),
            1,
            "稳态读取不得重复解析 index.json"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn update_config_switches_storage_dir_and_invalidates_old_index_cache() {
        let home = tempfile::tempdir().unwrap();
        let dir_a = home.path().join("dir-a");
        let dir_b = home.path().join("dir-b");
        seed_storage_dir(&dir_a, "session-a", "img-a");
        seed_storage_dir(&dir_b, "session-b", "img-b");

        let cfg_a = PlaygroundConfig {
            storage_dir: dir_a.to_string_lossy().into_owned(),
            ..Default::default()
        };
        config::save(home.path(), cfg_a).unwrap();

        let service = ImagePlaygroundService::default();
        let snap_a = service.index_snapshot(home.path()).await.unwrap();
        assert!(snap_a.images.contains_key("img-a"));
        assert!(!snap_a.images.contains_key("img-b"));
        assert_eq!(
            service.test_hooks().index_load_count.load(Ordering::SeqCst),
            1
        );

        // 切换 storage_dir 后自动清空旧目录索引缓存，下次读取加载新目录。
        let cfg_b = PlaygroundConfig {
            storage_dir: dir_b.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let updated = service.update_config(home.path(), cfg_b).await.unwrap();
        assert_eq!(updated.1, dir_b);

        let snap_b = service.index_snapshot(home.path()).await.unwrap();
        assert!(snap_b.images.contains_key("img-b"));
        assert!(!snap_b.images.contains_key("img-a"));
        assert_eq!(
            service.test_hooks().index_load_count.load(Ordering::SeqCst),
            2
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn save_index_failure_does_not_pollute_committed_memory_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let storage_dir = home.path().join("image-playground");
        seed_storage_dir(&storage_dir, "s1", "img-1");

        let service = ImagePlaygroundService::default();
        let before = service.index_snapshot(home.path()).await.unwrap();
        assert_eq!(before.sessions.len(), 1);

        service
            .test_hooks()
            .fail_next_save_index
            .store(true, Ordering::SeqCst);

        let err = service
            .mutate_index(home.path(), |_cfg, _dir, index, _pending| {
                index.sessions.push(PlaygroundSession {
                    id: "s2-uncommitted".into(),
                    title: "should-rollback".into(),
                    created_at_ms: 2,
                    updated_at_ms: 2,
                    model: None,
                    params: ImageGenParams::default(),
                    turns: Vec::new(),
                });
                Ok(MutationOutcome::Commit {
                    result: (),
                    trash_paths: Vec::new(),
                    remove_paths: Vec::new(),
                })
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ServiceError::Internal(_)));

        // 内存快照必须保持上一次已提交状态，绝不被失败变更污染。
        let after = service.index_snapshot(home.path()).await.unwrap();
        assert_eq!(after.sessions.len(), 1);
        assert_eq!(after.sessions[0].id, "s1");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coalescing_writer_persists_latest_playground_index_monotonically() {
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let gate = Arc::new(std::sync::Mutex::new(Some((
            Arc::clone(&started),
            Arc::clone(&release),
        ))));
        let write_count = Arc::new(AtomicUsize::new(0));
        let storage_dir = dir.path().to_path_buf();

        let writer = CoalescingWriter::new({
            let gate = Arc::clone(&gate);
            let write_count = Arc::clone(&write_count);
            move |snapshot: PlaygroundIndex| {
                let gate = Arc::clone(&gate);
                let write_count = Arc::clone(&write_count);
                let dir = storage_dir.clone();
                async move {
                    let first_gate = gate.lock().unwrap().take();
                    if let Some((started, release)) = first_gate {
                        started.notify_one();
                        release.notified().await;
                    }
                    write_count.fetch_add(1, Ordering::SeqCst);
                    moc_shared::task::spawn_blocking(move || {
                        let (writer, _) = store::edit_index(&dir)?;
                        writer.save(&snapshot)
                    })
                    .await
                    .unwrap()
                    .unwrap();
                }
            }
        });

        let make_index = |title: &str| PlaygroundIndex {
            version: 1,
            sessions: vec![PlaygroundSession {
                id: "s1".into(),
                title: title.into(),
                created_at_ms: 1,
                updated_at_ms: 1,
                model: None,
                params: ImageGenParams::default(),
                turns: Vec::new(),
            }],
            ..Default::default()
        };

        writer.schedule(make_index("v1"));
        started.notified().await;
        writer.schedule(make_index("v2"));
        writer.schedule(make_index("v3"));
        release.notify_one();
        writer.flush().await;

        assert_eq!(write_count.load(Ordering::SeqCst), 2);
        let persisted = store::load_index(dir.path()).unwrap();
        assert_eq!(persisted.sessions[0].title, "v3");
    }
}
