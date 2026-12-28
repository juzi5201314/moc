//! 受管 Git Worktree 核心引擎。
//!
//! 职责边界：
//! - 托管目录布局与清单读写（默认 `~/.moc/worktrees/<repo-key>/<wt-id>`，支持 `[worktree].base_dir` 覆盖）；
//! - 仓库级串行写锁，防止并发 `git worktree add/remove/prune` 争用索引锁；
//! - Git 操作（`git_ops`）、跨平台零依赖 CoW Reflink（`reflink`）、分层缓存与依赖装配（`hydrate`）
//!   及零风险 GC / 启动对账 / 引用计数（`gc`）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex as SyncMutex;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub mod gc;
pub mod git_ops;
pub mod hydrate;
pub mod reflink;

/// 写入受管工作树根目录的托管清单文件名（同时加入仓库 `info/exclude`，确保 `git status` 干净）。
pub const WORKTREE_MARKER_FILE: &str = ".moc-worktree.json";
/// 写入 `<worktree_dir>/<repo-key>/` 的仓库元信息文件，供全局巡检反查 `repo_root`。
pub const REPO_META_FILE: &str = ".repo-meta.json";

/// 受管工作树持久化清单（单一事实标记，用于区分 moc 托管 vs 用户手工创建的 worktree）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeManifest {
    pub id: String,
    pub repo_root: String,
    pub base_branch: String,
    pub branch: String,
    pub created_at_ms: u64,
    /// 该分支是否由 moc 按前缀自动生成。
    #[serde(default)]
    pub auto_branch: bool,
    /// 若本工作树配置了独立/共享 `CARGO_TARGET_DIR`，记录其解析路径供沙盒与清理参考。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_target_dir: Option<String>,
}

/// 仓库桶元信息（`<worktree_dir>/<repo-key>/.repo-meta.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoBucketMeta {
    pub repo_root: String,
}

static REPO_LOCKS: LazyLock<SyncMutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| SyncMutex::new(HashMap::new()));

/// 返回仓库粒度的异步串行写锁，避免同一仓库并发 `git worktree` 操作互撞 `.git/*.lock`。
pub fn repo_write_lock(repo_root: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let key = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let mut map = REPO_LOCKS.lock();
    Arc::clone(
        map.entry(key)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// 由主仓库 canonical 路径生成人类可读且防碰撞的目录桶名：`<slug>-<hash8>`。
pub fn repo_key(repo_root: &Path) -> String {
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let raw = canonical.to_string_lossy();
    let hash = xxhash_rust::xxh3::xxh3_64(raw.as_bytes());
    let base = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let slug: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "repo" } else { slug };
    let short_slug: String = slug.chars().take(28).collect();
    format!("{short_slug}-{:08x}", (hash & 0xffff_ffff) as u32)
}

/// 计算受管工作树存放目录：`<worktree_dir>/<repo-key>/<wt-id>`。
pub fn worktree_path_for(worktree_dir: &Path, repo_root: &Path, wt_id: &str) -> PathBuf {
    worktree_dir.join(repo_key(repo_root)).join(wt_id)
}

/// 计算 `SharedPool` 策略下的共享 Cargo target 目录：`<worktree_dir>/<repo-key>/.shared-target`。
pub fn shared_cargo_pool_dir(worktree_dir: &Path, repo_root: &Path) -> PathBuf {
    worktree_dir.join(repo_key(repo_root)).join(".shared-target")
}

/// 读取受管工作树清单文件；非托管目录返回 `None`。
pub fn read_manifest(worktree_root: &Path) -> Option<WorktreeManifest> {
    let text = std::fs::read_to_string(worktree_root.join(WORKTREE_MARKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 原子写入托管清单文件及上级仓库桶元信息，并确保 `.moc-worktree.json` 被仓库 `info/exclude` 忽略。
pub fn write_manifest(
    worktree_dir: &Path,
    worktree_root: &Path,
    manifest: &WorktreeManifest,
) -> Result<(), CoreError> {
    let bucket_dir = worktree_dir.join(repo_key(Path::new(&manifest.repo_root)));
    std::fs::create_dir_all(&bucket_dir)?;
    let bucket_meta = serde_json::to_string_pretty(&RepoBucketMeta {
        repo_root: manifest.repo_root.clone(),
    })
    .map_err(|err| CoreError::Session(err.to_string()))?;
    std::fs::write(bucket_dir.join(REPO_META_FILE), bucket_meta)?;

    let body = serde_json::to_string_pretty(manifest)
        .map_err(|err| CoreError::Session(err.to_string()))?;
    std::fs::write(worktree_root.join(WORKTREE_MARKER_FILE), body)?;

    if let Some(git) = crate::service::git::discover_git_fast(worktree_root) {
        let common = crate::service::git::common_git_dir(&git.git_dir);
        let _ = ensure_git_exclude(&common, WORKTREE_MARKER_FILE);
    }
    Ok(())
}

/// 若 `cwd` 位于 moc 托管的工作树内，返回 `(worktree_root, WorktreeManifest)`。
pub fn find_managed_worktree(cwd: &Path) -> Option<(PathBuf, WorktreeManifest)> {
    let root = crate::service::git::find_repo_root_fast(cwd)?;
    let manifest = read_manifest(&root)?;
    Some((root, manifest))
}

/// 向 `<common_git_dir>/info/exclude` 幂等追加一条排除规则，避免托管标记污染 `git status`。
pub fn ensure_git_exclude(common_git_dir: &Path, pattern: &str) -> std::io::Result<()> {
    let info_dir = common_git_dir.join("info");
    std::fs::create_dir_all(&info_dir)?;
    let exclude = info_dir.join("exclude");
    let existing = std::fs::read_to_string(&exclude).unwrap_or_default();
    if existing.lines().any(|line| line.trim() == pattern) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(pattern);
    updated.push('\n');
    std::fs::write(exclude, updated)
}
