//! 受管工作树全域盘点、引用计数保护、磁盘占用统计、启动对账与零风险自动 GC。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use moc_protocol::methods::{
    SessionInfo, SessionWorktreeStatus, WorktreeEntry, WorktreeSessionRef, WorktreeWarnings,
    WorkspaceWorktreeGcParams, WorkspaceWorktreeGcResult, WorkspaceWorktreeListParams,
    WorkspaceWorktreeListResult,
};

use super::git_ops::{inspect_worktree_state, prune_repo_worktrees, remove_worktree, resolve_main_repo_root};
use super::reflink::probe_cow_support;
use super::{REPO_META_FILE, RepoBucketMeta, WorktreeManifest, read_manifest};
use crate::error::CoreError;
use crate::service::CoreInner;
use crate::session::store::now_ms;

/// 单次盘点磁盘占用时最多遍历的文件数，避免极端巨型目录拖慢 UI 刷新。
const MAX_DISK_WALK_ENTRIES: usize = 250_000;

/// 统计目录自身逻辑字节占用（不穿透 symlink，避免把主仓库共享 `target/` 重复计入）。
pub fn estimate_disk_bytes(root: &Path) -> u64 {
    if !root.exists() {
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

/// 收集全局所有受管工作树根目录（配置默认根目录 + 历史会话中记录过自定义位置的根目录）。
fn collect_worktree_roots(config_dir: &Path, sessions: &[SessionInfo]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let canonical = std::fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf());
    if seen.insert(canonical.clone()) {
        roots.push(canonical);
    }
    for session in sessions {
        if let Some(wt) = &session.worktree
            && wt.managed
        {
            let p = PathBuf::from(&wt.path);
            if let Some(bucket) = p.parent()
                && let Some(root) = bucket.parent()
            {
                let c = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                if seen.insert(c.clone()) {
                    roots.push(c);
                }
            }
        }
    }
    roots
}

/// 磁盘上发现的一条受管工作树记录。
#[derive(Debug, Clone)]
pub struct DiscoveredWorktree {
    pub path: PathBuf,
    pub manifest: WorktreeManifest,
}

/// 扫描受管根目录下所有含 `.moc-worktree.json` 的受管工作树，并收集已知仓库根（用于 `prune`）。
pub fn scan_managed_worktrees(roots: &[PathBuf]) -> (Vec<DiscoveredWorktree>, HashSet<PathBuf>) {
    let mut found = Vec::new();
    let mut repos = HashSet::new();
    let mut seen_paths = HashSet::new();

    for root in roots {
        let Ok(buckets) = std::fs::read_dir(root) else {
            continue;
        };
        for bucket in buckets.flatten() {
            let bucket_path = bucket.path();
            if !bucket_path.is_dir() {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(bucket_path.join(REPO_META_FILE))
                && let Ok(meta) = serde_json::from_str::<RepoBucketMeta>(&text)
            {
                repos.insert(PathBuf::from(meta.repo_root));
            }
            let Ok(children) = std::fs::read_dir(&bucket_path) else {
                continue;
            };
            for child in children.flatten() {
                let wt_path = child.path();
                if !wt_path.is_dir() {
                    continue;
                }
                let Some(manifest) = read_manifest(&wt_path) else {
                    continue;
                };
                let canonical = std::fs::canonicalize(&wt_path).unwrap_or(wt_path);
                if seen_paths.insert(canonical.clone()) {
                    repos.insert(PathBuf::from(&manifest.repo_root));
                    found.push(DiscoveredWorktree {
                        path: canonical,
                        manifest,
                    });
                }
            }
        }
    }
    (found, repos)
}

/// 汇总所有内存活跃 + 磁盘已落盘的顶层会话信息（含锁与运行状态）。
pub(crate) async fn collect_all_top_sessions(
    inner: &CoreInner,
) -> Result<Vec<(SessionInfo, bool, bool)>, CoreError> {
    let mut by_id: HashMap<String, (SessionInfo, bool, bool)> = HashMap::new();

    // 1. 先加载磁盘历史摘要（已带外部锁投影）。
    let disk_sessions = inner.sessions.list().await?;
    for info in disk_sessions {
        if info.is_subagent() {
            continue;
        }
        let locked = info.lock.is_some();
        by_id.insert(info.id.clone(), (info, locked, false));
    }

    // 2. 再用内存记录覆盖（包含尚未写盘的新建会话以及本进程持锁与运行态）。
    let loaded = inner.sessions.loaded_records();
    for (session_id, record) in loaded {
        let info = record.state.lock().await.session_info();
        if info.is_subagent() {
            continue;
        }
        let running = inner.operations.is_session_busy(&session_id);
        let holds_lease = inner.sessions.holds_write_lease(&session_id);
        let locked = running || holds_lease || info.lock.is_some();
        by_id.insert(session_id, (info, locked, running));
    }

    Ok(by_id.into_values().collect())
}

/// 统计指定 `worktree_id` 当前仍被引用的顶层会话 ID（排除 `exclude_session_id`）。
pub(crate) async fn referencing_sessions(
    inner: &CoreInner,
    worktree_id: &str,
    exclude_session_id: Option<&str>,
) -> Result<Vec<(SessionInfo, bool, bool)>, CoreError> {
    let all = collect_all_top_sessions(inner).await?;
    Ok(all
        .into_iter()
        .filter(|(info, _, _)| {
            exclude_session_id != Some(info.id.as_str())
                && info.worktree.as_ref().is_some_and(|wt| {
                    wt.managed
                        && wt.id == worktree_id
                        && !matches!(
                            wt.status,
                            SessionWorktreeStatus::Cleaned | SessionWorktreeStatus::DetachedMain
                        )
                })
        })
        .collect())
}

/// `workspace/worktree_list` 核心实现。
pub(crate) async fn list_worktrees(
    inner: &CoreInner,
    params: &WorkspaceWorktreeListParams,
) -> Result<WorkspaceWorktreeListResult, CoreError> {
    let base_config = inner.config();
    let probe_path = params
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| base_config.cwd.clone());

    let resolved_repo = resolve_main_repo_root(&probe_path).await.ok();
    let effective_config = if let Some(ref repo) = resolved_repo {
        inner.project_config(repo).unwrap_or_else(|_| Arc::clone(&base_config))
    } else {
        Arc::clone(&base_config)
    };

    let (cow_supported, fs_label) = if probe_path.is_dir() {
        let p = probe_path.clone();
        moc_shared::task::spawn_blocking(move || probe_cow_support(&p))
            .await
            .map(|(ok, label)| (Some(ok), Some(label)))
            .unwrap_or((None, None))
    } else {
        (None, None)
    };

    let all_sessions = collect_all_top_sessions(inner).await?;
    let session_infos: Vec<SessionInfo> = all_sessions.iter().map(|(s, _, _)| s.clone()).collect();
    let roots = collect_worktree_roots(&effective_config.worktree_dir, &session_infos);
    let (discovered, _) =
        moc_shared::task::spawn_blocking(move || scan_managed_worktrees(&roots))
            .await
            .map_err(|err| CoreError::Session(err.to_string()))?;

    // 按 worktree_id 建立活跃/历史会话映射（仅计入未回收状态的引用）。
    let mut sessions_by_wt: HashMap<String, Vec<WorktreeSessionRef>> = HashMap::new();
    for (info, locked, running) in &all_sessions {
        if let Some(wt) = &info.worktree
            && wt.managed
            && !matches!(
                wt.status,
                SessionWorktreeStatus::Cleaned | SessionWorktreeStatus::DetachedMain
            )
        {
            sessions_by_wt
                .entry(wt.id.clone())
                .or_default()
                .push(WorktreeSessionRef {
                    session_id: info.id.clone(),
                    title: info.title.clone(),
                    locked: *locked,
                    running: *running,
                    updated_at_ms: info.updated_at_ms,
                });
        }
    }

    let mut all_entries = Vec::with_capacity(discovered.len());
    for item in discovered {
        let repo_path = PathBuf::from(&item.manifest.repo_root);
        let git_state = inspect_worktree_state(
            &repo_path,
            &item.path,
            &item.manifest.base_branch,
            &item.manifest.branch,
        )
        .await;

        let path_for_size = item.path.clone();
        let disk_bytes = moc_shared::task::spawn_blocking(move || estimate_disk_bytes(&path_for_size))
            .await
            .unwrap_or(0);

        let mut refs = sessions_by_wt.remove(&item.manifest.id).unwrap_or_default();
        refs.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
        let orphan = refs.is_empty();
        let locked = refs.iter().any(|r| r.locked || r.running);
        let last_active_ms = refs
            .iter()
            .map(|r| r.updated_at_ms)
            .max()
            .unwrap_or(item.manifest.created_at_ms);

        let clean = !git_state.status.has_changes() && git_state.status.conflicted == 0;
        let auto_clean_eligible =
            !locked && clean && (git_state.merged || git_state.ahead == 0);
        let effective_branch = git_state
            .current_branch
            .unwrap_or_else(|| item.manifest.branch.clone());

        all_entries.push(WorktreeEntry {
            id: item.manifest.id,
            repo_root: item.manifest.repo_root,
            path: item.path.to_string_lossy().into_owned(),
            base_branch: item.manifest.base_branch,
            branch: effective_branch,
            exists: git_state.exists,
            orphan,
            locked,
            status: git_state.status,
            ahead: git_state.ahead,
            behind: git_state.behind,
            merged: git_state.merged,
            auto_clean_eligible,
            disk_bytes,
            created_at_ms: item.manifest.created_at_ms,
            last_active_ms,
            sessions: refs,
        });
    }

    // 排序：孤儿置顶，其后按最近活跃降序。
    all_entries.sort_by(|a, b| {
        b.orphan
            .cmp(&a.orphan)
            .then_with(|| b.last_active_ms.cmp(&a.last_active_ms))
    });

    let repo_root_str = resolved_repo
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let total_disk_bytes: u64 = all_entries.iter().map(|e| e.disk_bytes).sum();
    let repo_count: u32 = if let Some(ref repo) = repo_root_str {
        all_entries
            .iter()
            .filter(|e| e.repo_root == *repo)
            .count() as u32
    } else {
        all_entries.len() as u32
    };

    let filtered: Vec<WorktreeEntry> = if params.all_repos {
        all_entries
    } else if let Some(ref repo) = repo_root_str {
        all_entries
            .into_iter()
            .filter(|e| e.repo_root == *repo)
            .collect()
    } else {
        all_entries
    };

    let orphan_count = filtered.iter().filter(|e| e.orphan).count() as u32;
    let cleanable_count = filtered.iter().filter(|e| e.auto_clean_eligible).count() as u32;
    let repo_limit = effective_config.worktree.warn_max_per_repo;
    let disk_limit_bytes = effective_config
        .worktree
        .warn_max_disk_mib
        .saturating_mul(1024 * 1024);

    let warnings = WorktreeWarnings {
        repo_count_exceeded: repo_limit > 0 && repo_count > repo_limit,
        repo_count,
        repo_limit,
        disk_exceeded: disk_limit_bytes > 0 && total_disk_bytes > disk_limit_bytes,
        total_disk_bytes,
        disk_limit_bytes,
        orphan_count,
        cleanable_count,
    };

    Ok(WorkspaceWorktreeListResult {
        repo_root: repo_root_str,
        cow_supported,
        fs_label,
        worktrees: filtered,
        warnings,
    })
}

/// 将指定受管工作树关联的历史会话状态更新为 `Cleaned`（保留完整聊天记录），并通知在线订阅者。
pub(crate) async fn mark_sessions_cleaned(
    inner: &CoreInner,
    worktree_id: &str,
    session_ids: &[String],
) -> Vec<String> {
    let mut updated = Vec::new();
    for session_id in session_ids {
        let Ok(record) = inner.sessions.get(session_id).await else {
            continue;
        };
        let current = record.state.lock().await.session_info();
        let Some(mut wt) = current.worktree else {
            continue;
        };
        if wt.id != worktree_id || wt.status == SessionWorktreeStatus::Cleaned {
            continue;
        }
        wt.status = SessionWorktreeStatus::Cleaned;
        wt.prepare_error = None;
        let cwd = current.cwd.clone();
        if inner
            .sessions
            .update_worktree(session_id, cwd, Some(wt))
            .await
            .is_ok()
        {
            updated.push(session_id.clone());
        }
    }
    updated
}

/// 执行零风险垃圾回收（`workspace/worktree_gc` 与周期维护共用）。
pub(crate) async fn run_gc(
    inner: &CoreInner,
    params: &WorkspaceWorktreeGcParams,
) -> Result<WorkspaceWorktreeGcResult, CoreError> {
    let list = list_worktrees(
        inner,
        &WorkspaceWorktreeListParams {
            cwd: params.cwd.clone(),
            all_repos: params.all_repos,
        },
    )
    .await?;

    let now = now_ms();
    let base_config = inner.config();
    let mut removed_ids = Vec::new();
    let mut freed_bytes = 0u64;
    let mut skipped_count = 0u32;

    for entry in list.worktrees {
        if !entry.auto_clean_eligible {
            skipped_count += 1;
            continue;
        }
        let repo_path = PathBuf::from(&entry.repo_root);
        let cfg = inner
            .project_config(&repo_path)
            .unwrap_or_else(|_| Arc::clone(&base_config));
        let grace_ms = cfg
            .worktree
            .auto_gc_grace_hours
            .saturating_mul(3600 * 1000);
        let idle_ms = now.saturating_sub(entry.last_active_ms);
        if !params.include_unexpired_clean && idle_ms < grace_ms {
            skipped_count += 1;
            continue;
        }
        if params.dry_run {
            removed_ids.push(entry.id);
            freed_bytes = freed_bytes.saturating_add(entry.disk_bytes);
            continue;
        }

        // 执行前再次确认无锁无新会话占用。
        let active_refs = referencing_sessions(inner, &entry.id, None).await?;
        if active_refs.iter().any(|(_, locked, running)| *locked || *running) {
            skipped_count += 1;
            continue;
        }

        let wt_path = PathBuf::from(&entry.path);
        match remove_worktree(
            &repo_path,
            &wt_path,
            &entry.base_branch,
            &entry.branch,
            false,
            false,
        )
        .await
        {
            Ok(_) => {
                let sids: Vec<String> = entry
                    .sessions
                    .iter()
                    .map(|s| s.session_id.clone())
                    .collect();
                let _ = mark_sessions_cleaned(inner, &entry.id, &sids).await;
                removed_ids.push(entry.id);
                freed_bytes = freed_bytes.saturating_add(entry.disk_bytes);
            }
            Err(_) => {
                skipped_count += 1;
            }
        }
    }

    Ok(WorkspaceWorktreeGcResult {
        dry_run: params.dry_run,
        removed_ids,
        freed_bytes,
        skipped_count,
    })
}

/// Core 启动时的非阻塞对账巡检：
/// 1. 对已知受管仓库执行 `git worktree prune` 清除悬空引用；
/// 2. 清理 0 会话引用且干净、0 提交的崩溃残留空工作树；
/// 3. 若开启了 `auto_gc_enabled`，顺手执行一次零风险超时回收。
pub(crate) async fn reconcile_on_startup(inner: &CoreInner) {
    let base_config = inner.config();
    let Ok(all_sessions) = collect_all_top_sessions(inner).await else {
        return;
    };
    let infos: Vec<SessionInfo> = all_sessions.iter().map(|(s, _, _)| s.clone()).collect();
    let roots = collect_worktree_roots(&base_config.worktree_dir, &infos);
    let Ok((discovered, repos)) =
        moc_shared::task::spawn_blocking(move || scan_managed_worktrees(&roots)).await
    else {
        return;
    };

    for repo in repos {
        prune_repo_worktrees(&repo).await;
    }

    let referenced_ids: HashSet<String> = infos
        .iter()
        .filter_map(|s| s.worktree.as_ref())
        .filter(|wt| wt.managed)
        .map(|wt| wt.id.clone())
        .collect();

    // 清理 0 会话关联、完全干净且 0 提交的崩溃残留空工作树。
    for item in discovered {
        if referenced_ids.contains(&item.manifest.id) {
            continue;
        }
        let repo_path = PathBuf::from(&item.manifest.repo_root);
        let state = inspect_worktree_state(
            &repo_path,
            &item.path,
            &item.manifest.base_branch,
            &item.manifest.branch,
        )
        .await;
        let clean = !state.status.has_changes() && state.status.conflicted == 0;
        if clean && state.ahead == 0 {
            let _ = remove_worktree(
                &repo_path,
                &item.path,
                &item.manifest.base_branch,
                &item.manifest.branch,
                false,
                false,
            )
            .await;
        }
    }

    if base_config.worktree.auto_gc_enabled {
        let _ = run_gc(
            inner,
            &WorkspaceWorktreeGcParams {
                cwd: None,
                all_repos: true,
                dry_run: false,
                include_unexpired_clean: false,
            },
        )
        .await;
    }
}

/// `Core::shutdown` 时清理本进程新建但从未产生任何消息（未写盘）、干净且 0 提交的临时受管工作树
/// （例如 `moc -w` 启动看一眼后直接退出）。
pub(crate) async fn cleanup_ephemeral_on_shutdown(inner: &CoreInner) {
    let loaded = inner.sessions.loaded_records();
    for (session_id, record) in loaded {
        let (info, has_transcript) = {
            let state = record.state.lock().await;
            (state.session_info(), !state.transcript.is_empty())
        };
        if has_transcript || info.is_subagent() {
            continue;
        }
        let Some(wt) = info.worktree else {
            continue;
        };
        if !wt.managed
            || matches!(
                wt.status,
                SessionWorktreeStatus::Cleaned | SessionWorktreeStatus::DetachedMain
            )
        {
            continue;
        }
        // 仅当 transcript 文件尚未落盘（完全未使用的空会话）且没有其他会话引用时回收。
        if record.paths.transcript.exists() {
            continue;
        }
        let others = referencing_sessions(inner, &wt.id, Some(&session_id))
            .await
            .unwrap_or_default();
        if !others.is_empty() {
            continue;
        }
        let repo_path = PathBuf::from(&wt.repo_root);
        let wt_path = PathBuf::from(&wt.path);
        let state = inspect_worktree_state(&repo_path, &wt_path, &wt.base_branch, &wt.branch).await;
        let clean = !state.status.has_changes() && state.status.conflicted == 0;
        if clean && state.ahead == 0 {
            let _ = remove_worktree(&repo_path, &wt_path, &wt.base_branch, &wt.branch, false, false)
                .await;
        }
    }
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
        assert_eq!(cfg.auto_gc_grace_hours, 72);
        assert_eq!(cfg.warn_max_per_repo, 5);
        assert_eq!(cfg.warn_max_disk_mib, 2048);
        assert!(cfg.auto_gc_enabled);
        assert!(cfg.cow_clone_deps);
        assert!(cfg.offline_install_fallback);
        assert!(cfg.setup.is_empty());
    }
}
