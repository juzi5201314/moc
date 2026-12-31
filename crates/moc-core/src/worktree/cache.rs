//! 仅回收由moc创建并登记的独立 Cargo 池。主仓库 target 从不进入这里。
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::registry::{Registration, RepoGuard, invalid};
use super::shared_cargo_pool_dir;
use crate::config::editor::write_atomic;
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::store::now_ms;

#[derive(Serialize, Deserialize)]
struct Pool {
    repo: PathBuf,
    path: PathBuf,
    last_used_ms: u64,
}

fn index(home: &Path, pool: &Path) -> PathBuf {
    let key = xxhash_rust::xxh3::xxh3_128(pool.to_string_lossy().as_bytes());
    home.join("worktree-registry").join(format!("{key:x}.pool"))
}

pub fn ensure_pool(home: &Path, wt: &Path, repo: &Path) -> Result<(), CoreError> {
    let root = wt.parent().and_then(Path::parent).ok_or_else(invalid)?;
    let path = shared_cargo_pool_dir(root, repo);
    let record = index(home, &path);
    if path.is_symlink() || path.parent() != wt.parent() {
        return Err(invalid());
    }
    if !path.try_exists()? {
        fs::create_dir(&path)?;
    } else if !record.try_exists()? {
        // 无法证明归属的旧缓存只允许复用，不得收编后删除。
        return Ok(());
    }
    let pool = Pool {
        repo: repo.to_owned(),
        path,
        last_used_ms: now_ms(),
    };
    write_atomic(
        &record,
        &serde_json::to_string(&pool).map_err(|_| invalid())?,
    )
}

pub async fn collect(inner: &CoreInner) -> Result<(), CoreError> {
    let config = inner.config();
    let registry = config.home.join("worktree-registry");
    if !registry.try_exists()? {
        return Ok(());
    }
    for entry in fs::read_dir(&registry)? {
        let file = entry?.path();
        if file.extension().is_none_or(|s| s != "pool") {
            continue;
        }
        let mut pool: Pool = serde_json::from_slice(&fs::read(&file)?).map_err(|_| invalid())?;
        let cfg = inner.project_config(&pool.repo)?;
        if !cfg.worktree.auto_gc_enabled || file != index(&config.home, &pool.path) {
            continue;
        }
        let Some(_guard) = RepoGuard::try_acquire(&config.home, &pool.repo)? else {
            continue;
        };
        let bucket = pool.path.parent().ok_or_else(invalid)?;
        // 若登记损坏或被移走，同桶下尚在使用的检出也能阻止共享池被误清。
        let checkouts = bucket.try_exists()?
            && fs::read_dir(bucket)?.any(|entry| {
                entry.is_err()
                    || entry.is_ok_and(|item| item.file_name().to_string_lossy().starts_with("wt_"))
            });
        if checkouts
            || Registration::all(&config.home)?
                .iter()
                .any(|r| r.path.parent() == Some(bucket))
        {
            pool.last_used_ms = now_ms();
            write_atomic(&file, &serde_json::to_string(&pool).map_err(|_| invalid())?)?;
            continue;
        }
        if pool.path.try_exists()? {
            if pool.path.canonicalize()? != pool.path
                || pool.path
                    != shared_cargo_pool_dir(bucket.parent().ok_or_else(invalid)?, &pool.repo)
            {
                continue;
            }
            let expired = now_ms().saturating_sub(pool.last_used_ms)
                >= cfg.worktree.auto_gc_grace_hours.saturating_mul(3_600_000);
            let limit = cfg.worktree.warn_max_disk_mib.saturating_mul(1024 * 1024);
            let path = pool.path;
            let removed = moc_shared::task::spawn_blocking(move || -> std::io::Result<bool> {
                if !expired && (limit == 0 || super::gc::estimate_disk_bytes(&path) <= limit) {
                    return Ok(false);
                }
                fs::remove_dir_all(path)?;
                Ok(true)
            })
            .await
            .map_err(|e| CoreError::Session(e.to_string()))??;
            if !removed {
                continue;
            }
        }
        fs::remove_file(file)?;
    }
    Ok(())
}
