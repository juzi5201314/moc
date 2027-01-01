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
    pub sweep: Option<moc_protocol::WorkspaceSwarmCleanupResult>,
    pub sweep_offset: usize,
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
            sweep: None,
            sweep_offset: 0,
        }
    }

    pub fn total_disk_bytes(&self) -> u64 {
        self.entries.iter().map(|entry| entry.disk_bytes).sum()
    }

    pub fn selected_entry(&self) -> Option<&WorktreeEntry> {
        self.entries.get(self.selected)
    }

    pub fn swarm_ids(&self, root: &str) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| {
                e.swarm.as_ref().is_some_and(|s| {
                    s.session_id == root
                        && !s.transferred
                        && matches!(s.state.as_str(), "leftover" | "removing")
                })
            })
            .map(|e| e.id.clone())
            .collect()
    }

    pub fn apply_list(&mut self, list: moc_protocol::WorkspaceWorktreeListResult) {
        self.error = None;
        self.loading = false;
        self.cow_supported = list.cow_supported;
        self.fs_label = list.fs_label;
        self.entries = list.worktrees;
        self.warnings = Some(list.warnings);
        self.pending_remove = None;
        self.clamp_selection();
    }
    pub fn apply_sweep(&mut self, result: moc_protocol::WorkspaceSwarmCleanupResult) {
        self.loading = false;
        self.sweep_offset = 0;
        self.error = None;
        self.sweep = Some(result);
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

#[cfg(test)]
#[test]
fn swarm_preview_and_partial_cleanup_keep_changed_and_failed_items() {
    use moc_protocol::{SwarmCleanupItem, WorkspaceSwarmCleanupResult};
    let mut modal = WorktreesModalState::loading("repo".into(), false);
    let response = |statuses: [&str; 3], token: Option<String>| WorkspaceSwarmCleanupResult {
        token,
        items: statuses
            .into_iter()
            .enumerate()
            .map(|(i, status)| SwarmCleanupItem {
                id: format!("wt_{i}"),
                task: format!("task-{i}"),
                path: format!("/tmp/wt_{i}"),
                branch: String::new(),
                changes: vec!["a".into()],
                disk_bytes: 100,
                status: status.into(),
                reason: match status {
                    "failed" => "locked",
                    "skipped" => "changed",
                    _ => "",
                }
                .into(),
            })
            .collect(),
    };
    let inventory = |count| moc_protocol::WorkspaceWorktreeListResult {
        worktrees: (0..count)
            .map(|i| WorktreeEntry {
                id: format!("wt_{i}"),
                path: format!("/tmp/wt_{i}"),
                repo_root: "repo".into(),
                base_branch: "main".into(),
                branch: String::new(),
                exists: true,
                orphan: false,
                locked: true,
                status: Default::default(),
                ahead: 0,
                behind: 0,
                merged: false,
                kept: false,
                can_release: false,
                auto_gc: false,
                cleanup_error: None,
                auto_clean_eligible: false,
                disk_bytes: 100,
                created_at_ms: 1,
                last_active_ms: 1,
                sessions: Vec::new(),
                swarm: Some(moc_protocol::SwarmWorktreeOwner {
                    session_id: "root".into(),
                    swarm_id: "swarm".into(),
                    task: format!("task-{i}"),
                    state: "leftover".into(),
                    transferred: false,
                }),
            })
            .collect(),
        ..Default::default()
    };
    modal.apply_list(inventory(3));
    modal.selected = 2;
    assert!(modal.swarm_ids("other").is_empty());
    modal.apply_sweep(response(["ready"; 3], Some("preview".into())));
    assert!(modal.sweep.as_ref().unwrap().token.is_some());
    assert_eq!(modal.total_disk_bytes(), 300);
    modal.apply_sweep(response(["skipped", "failed", "success"], None));
    modal.apply_list(inventory(2));
    assert_eq!(modal.selected, 1);
    assert_eq!(modal.total_disk_bytes(), 200);
    assert_eq!(modal.swarm_ids("root"), ["wt_0", "wt_1"]);
    let result = modal.sweep.unwrap();
    assert!(result.token.is_none());
    assert_eq!(result.items[0].reason, "changed");
    assert_eq!(result.items[1].reason, "locked");
    assert_eq!(result.items[2].status, "success");
}
