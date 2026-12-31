//! 受管 Git 工作树。删除目录和分支时须持有仓库锁。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod cache;
mod inspect;
mod inventory;
pub(crate) mod lifecycle;
pub(crate) mod open;
pub(crate) mod registry;

pub(crate) use inventory::busy as session_busy;

pub mod gc;
pub mod git_ops;
pub mod hydrate;
pub mod reflink;
pub(crate) mod swarm;
pub(crate) mod turbo;

/// 登记簿中的创建信息，不从检出目录恢复授权。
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
}

/// 仓库目录名包含路径哈希，区分不同位置的同名仓库。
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
    worktree_dir
        .join(repo_key(repo_root))
        .join(".shared-target")
}
