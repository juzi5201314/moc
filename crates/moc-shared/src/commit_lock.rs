//! 进程内文件提交锁：供 `moc-core`（hashline / fs 工具）与 `moc-web`（`/fs/raw`）共享同一份锁表。

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use tokio::sync::{Mutex, MutexGuard};

const COMMIT_LOCK_COUNT: usize = 64;
static COMMIT_LOCKS: LazyLock<[Mutex<()>; COMMIT_LOCK_COUNT]> =
    LazyLock::new(|| std::array::from_fn(|_| Mutex::new(())));

/// 规范化提交锁路径，覆盖目标尚不存在但父目录包含符号链接的情况。
pub fn resolve_commit_lock_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| path.to_owned()),
        _ => path.to_owned(),
    }
}

/// 串行化进程内的文件提交（异步版本）。
pub async fn lock_commit_paths(
    source: &Path,
    target: Option<&Path>,
) -> Vec<MutexGuard<'static, ()>> {
    lock_commit_batch(std::iter::once(source).chain(target)).await
}

/// 批量提交按锁槽而非路径排序，哈希冲突和同一路径只上锁一次。
pub async fn lock_commit_batch<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
) -> Vec<MutexGuard<'static, ()>> {
    let mut slots: Vec<_> = paths.into_iter().map(commit_lock_slot).collect();
    slots.sort_unstable();
    slots.dedup();

    let mut guards = Vec::with_capacity(slots.len());
    for slot in slots {
        guards.push(COMMIT_LOCKS[slot].lock().await);
    }
    guards
}

/// 串行化进程内的文件提交（阻塞版本，供 `spawn_blocking` 场景使用）。
pub fn lock_commit_paths_blocking(
    source: &Path,
    target: Option<&Path>,
) -> Vec<MutexGuard<'static, ()>> {
    let mut slots = vec![commit_lock_slot(source)];
    if let Some(target) = target {
        slots.push(commit_lock_slot(target));
    }
    slots.sort_unstable();
    slots.dedup();

    slots
        .into_iter()
        .map(|slot| COMMIT_LOCKS[slot].blocking_lock())
        .collect()
}

fn commit_lock_slot(path: &Path) -> usize {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish() as usize % COMMIT_LOCK_COUNT
}
