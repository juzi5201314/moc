//! 事件与定时巡检共用。仓库无法解析时不扩大作用域，预览不写锁、状态、缓存或 Git 引用。
use std::path::Path;
use std::sync::Arc;

use moc_protocol::methods::{WorkspaceWorktreeGcParams, WorkspaceWorktreeGcResult};

use super::inspect::inspect;
pub(crate) use super::inventory::list_worktrees;
use super::inventory::{disk_bytes, foreign_creator, references};
use super::lifecycle::{RemovePolicy, occupied, release_all};
use super::registry::{Registration, RepoGuard};
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::store::now_ms;

/// 单次盘点磁盘占用时最多遍历的文件数，避免极端巨型目录拖慢 UI 刷新。
const MAX_DISK_WALK_ENTRIES: usize = 250_000;

/// 统计目录自身逻辑字节占用（不穿透 symlink，避免把主仓库共享 `target/` 重复计入）。
pub fn estimate_disk_bytes(root: &Path) -> u64 {
    if root.is_symlink() || !root.exists() {
        return 0;
    }
    let mut total: u64 = 0;
    let mut visited = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_DISK_WALK_ENTRIES {
                return total;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Manual,
    Automatic,
    Leaving,
    Shutdown,
}

pub(crate) async fn run_gc(
    inner: &CoreInner,
    params: &WorkspaceWorktreeGcParams,
) -> Result<WorkspaceWorktreeGcResult, CoreError> {
    sweep(inner, params, Trigger::Manual).await
}

async fn sweep(
    inner: &CoreInner,
    params: &WorkspaceWorktreeGcParams,
    trigger: Trigger,
) -> Result<WorkspaceWorktreeGcResult, CoreError> {
    let cfg = inner.config();
    let scope = if params.all_repos {
        None
    } else {
        let cwd = params.cwd.as_deref().map(Path::new).unwrap_or(&cfg.cwd);
        Some(super::git_ops::resolve_main_repo_root(cwd).await?)
    };
    let mut result = WorkspaceWorktreeGcResult {
        dry_run: params.dry_run,
        ..Default::default()
    };
    let mut rows = Registration::all(&cfg.home)?;
    rows.retain(|r| scope.as_deref().is_none_or(|repo| r.repo() == repo));
    rows.sort_by(|a, b| a.repo().cmp(b.repo()));
    let shutdown = trigger == Trigger::Shutdown;
    let automatic = trigger != Trigger::Manual;
    // 同仓库所有 fork、创建、重建与会话移除都在同一内核锁下重新盘点。
    for bucket in rows.chunk_by(|a, b| a.repo() == b.repo()) {
        result.skipped_count += bucket.len() as u32;
        let repo = bucket[0].repo();
        let settings = match inner.project_config(repo) {
            Ok(config) => config,
            Err(err) => {
                tracing::warn!(%err,repo=%repo.display(),"无法读取工作树策略，保留并等待重试");
                continue;
            }
        };
        if automatic && !settings.worktree.auto_gc_enabled {
            continue;
        }
        let guard = if params.dry_run {
            None
        } else if trigger != Trigger::Automatic {
            Some(RepoGuard::acquire(&cfg.home, repo).await?)
        } else {
            let Some(guard) = RepoGuard::try_acquire(&cfg.home, repo)? else {
                continue;
            };
            Some(guard)
        };
        let mut sessions = references(inner).await?;
        for original in bucket {
            let Ok(mut row) = Registration::load(&cfg.home, &original.manifest.id) else {
                continue;
            };
            if super::swarm::check_unowned(&cfg.home, &row).is_err() {
                continue;
            }
            if row.keep || row.repo() != repo || foreign_creator(inner, &row) {
                continue;
            }
            let refs = sessions.remove(&row.manifest.id).unwrap_or_default();
            let occupied = refs.iter().any(|r| occupied(inner, r, shutdown));
            // 即使会话尚在使用，后台巡检也要为主动提醒收集合并证据。
            if occupied && !(trigger == Trigger::Automatic && params.all_repos) {
                continue;
            }
            let recovering = row.removing && !row.path.try_exists()? && !row.path.is_symlink();
            let online = automatic && !shutdown;
            if !recovering {
                let state = match inspect(&row, online).await {
                    Ok(state) => state,
                    Err(err) => {
                        if let Some(lock) = guard.as_ref() {
                            row.error = Some(err.to_string());
                            row.save(&cfg.home, lock)?;
                        }
                        continue;
                    }
                };
                if state.verified_pr
                    && row.merged_pr_head.as_ref() != Some(&state.head)
                    && let Some(lock) = guard.as_ref()
                {
                    row.merged_pr_head = Some(state.head.clone());
                    row.save(&cfg.home, lock)?;
                }
                if !state.reclaimable() {
                    continue;
                }
                let last = refs
                    .iter()
                    .map(|r| r.updated_at_ms)
                    .max()
                    .unwrap_or(row.manifest.created_at_ms);
                let expired = now_ms().saturating_sub(last)
                    >= settings
                        .worktree
                        .auto_gc_grace_hours
                        .saturating_mul(3_600_000);
                let unused = shutdown
                    && refs.len() == 1
                    && !inner
                        .sessions
                        .get(&refs[0].session_id)
                        .await?
                        .is_persisted()
                        .await;
                if !state.landed
                    && !unused
                    && !refs.is_empty()
                    && !expired
                    && !params.include_unexpired_clean
                {
                    continue;
                }
            }
            if occupied {
                continue;
            }
            let size = disk_bytes(&row.path).await;
            if let Some(lock) = guard.as_ref()
                && let Err(err) = release_all(
                    inner,
                    lock,
                    &mut row,
                    &refs,
                    RemovePolicy::default(),
                    shutdown,
                )
                .await
            {
                row.error = Some(err.to_string());
                row.save(&cfg.home, lock)?;
                tracing::warn!(%err,worktree=%row.manifest.id,"工作树暂未回收，将自动重试");
                continue;
            }
            result.skipped_count -= 1;
            result.removed_ids.push(row.manifest.id);
            result.freed_bytes = result.freed_bytes.saturating_add(size);
        }
    }
    if automatic && !result.removed_ids.is_empty() {
        *inner.worktree_report.lock() = (
            now_ms(),
            result.removed_ids.len() as u32,
            result.freed_bytes,
        );
    }
    Ok(result)
}

async fn automatic(inner: &CoreInner, repo: Option<&str>, trigger: Trigger) {
    let params = WorkspaceWorktreeGcParams {
        all_repos: repo.is_none(),
        cwd: repo.map(str::to_owned),
        ..Default::default()
    };
    if let Err(err) = sweep(inner, &params, trigger).await {
        tracing::warn!(%err,"工作树巡检失败，将在下次维护重试");
    }
}

pub(crate) async fn maintain(inner: &CoreInner) {
    crate::swarm::reconcile::maintain(inner).await;
    automatic(inner, None, Trigger::Automatic).await;
    if let Err(err) = super::cache::collect(inner).await {
        tracing::warn!(%err,"独立缓存池回收失败，保留登记等待重试");
    }
}

pub(crate) async fn reconcile_on_startup(inner: &CoreInner) {
    maintain(inner).await;
}
pub(crate) async fn cleanup_on_shutdown(inner: &CoreInner) {
    crate::swarm::reconcile::maintain(inner).await;
    automatic(inner, None, Trigger::Shutdown).await;
}
pub(crate) async fn revisit(inner: &CoreInner, repo: &str) {
    automatic(inner, Some(repo), Trigger::Leaving).await;
}

/// 任务结束或订阅离开时，同仓库可能刚刚从其他工作区完成合并。
pub(crate) fn schedule(inner: &Arc<CoreInner>, cwd: String) {
    if !inner.config().home.join("worktree-registry").is_dir() {
        return;
    }
    let weak = Arc::downgrade(inner);
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        if let Some(inner) = weak.upgrade() {
            automatic(&inner, Some(&cwd), Trigger::Automatic).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WorktreeConfig;

    #[test]
    fn repo_key_is_deterministic_and_sanitized() {
        let k1 = super::super::repo_key(Path::new("/tmp/My Repo.Name"));
        let k2 = super::super::repo_key(Path::new("/tmp/My Repo.Name"));
        assert_eq!(k1, k2);
        assert!(k1.starts_with("my-repo-name-"));
    }

    #[test]
    fn estimate_disk_bytes_skips_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        std::fs::write(external.path().join("big.bin"), vec![0u8; 4096]).unwrap();
        std::fs::write(dir.path().join("small.txt"), b"hello").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(external.path(), dir.path().join("linked")).unwrap();
        let bytes = estimate_disk_bytes(dir.path());
        assert_eq!(bytes, 5);
    }

    #[test]
    fn worktree_config_defaults_match_design() {
        let cfg = WorktreeConfig::default();
        assert_eq!(cfg.branch_prefix, "moc/");
        assert_eq!(cfg.auto_gc_grace_hours, 24);
        assert_eq!(cfg.warn_max_per_repo, 5);
        assert_eq!(cfg.warn_max_disk_mib, 2048);
        assert!(cfg.auto_gc_enabled);
        assert!(cfg.cow_clone_deps);
        assert!(cfg.offline_install_fallback);
        assert!(cfg.setup.is_empty());
    }
}
