use moc_protocol::methods::{GitWorktreeStatus, WorktreeEntry, WorktreeWarnings};

use super::ModelScroll;

/// `/worktree` 工作树管理模态状态。
#[derive(Debug, Clone)]
pub struct WorktreesModalState {
    /// 当前仓库基准路径（单仓库视图的查询路径）。
    pub cwd: String,
    /// `false` = 当前仓库，`true` = 全部仓库（`Tab` 切换）。
    pub all_repos: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub cow_supported: Option<bool>,
    pub fs_label: Option<String>,
    pub entries: Vec<WorktreeEntry>,
    pub warnings: Option<WorktreeWarnings>,
    pub selected: usize,
    pub offset: usize,
    pub scroll: ModelScroll,
    pub pointer: Option<ratatui::layout::Position>,
    /// 待二次确认强制移除的条目索引（脏工作区或存在未合并提交时启用）。
    pub pending_remove: Option<usize>,
}

impl WorktreesModalState {
    pub fn loading(cwd: String, all_repos: bool) -> Self {
        Self {
            cwd,
            all_repos,
            loading: true,
            error: None,
            cow_supported: None,
            fs_label: None,
            entries: Vec::new(),
            warnings: None,
            selected: 0,
            offset: 0,
            scroll: ModelScroll::default(),
            pointer: None,
            pending_remove: None,
        }
    }

    pub fn total_disk_bytes(&self) -> u64 {
        self.entries.iter().map(|entry| entry.disk_bytes).sum()
    }

    pub fn selected_entry(&self) -> Option<&WorktreeEntry> {
        self.entries.get(self.selected)
    }

    pub fn clamp_selection(&mut self) {
        if self.entries.is_empty() {
            self.selected = 0;
            self.offset = 0;
            self.pending_remove = None;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
            if self
                .pending_remove
                .is_some_and(|idx| idx >= self.entries.len())
            {
                self.pending_remove = None;
            }
        }
    }
}

pub fn dirty_file_count(status: &GitWorktreeStatus) -> u32 {
    status.staged + status.unstaged + status.untracked + status.conflicted
}

pub fn format_worktree_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}
