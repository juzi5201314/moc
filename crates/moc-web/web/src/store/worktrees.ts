import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type {
  GitWorktreeStatus,
  SessionInfo,
  SwarmCleanupAction,
  WorkspaceSwarmCleanupResult,
  WorkspaceWorktreeCleanResult,
  WorkspaceWorktreeGcResult,
  WorkspaceWorktreeListResult,
  WorkspaceWorktreeOpenParams,
  WorkspaceWorktreeOpenResult,
  WorkspaceWorktreePrepareActionResult,
  WorkspaceWorktreeRecreateResult,
  WorkspaceWorktreeRemoveResult,
  WorktreeEntry,
  WorktreePrepareDecision,
  WorktreeWarnings,
} from "@/protocol/types";
import { switchWorktreeFiles } from "./files";
import { useSessions } from "./sessions";
import { useTranscript } from "./transcript";

export type WorktreesState = {
  sweep: { sessionId: string; ids: string[]; result: WorkspaceSwarmCleanupResult } | null;
  sweeping: boolean;
  dismissSweep: () => void;
  swarmCleanup: (sessionId: string, action: SwarmCleanupAction, ids: string[]) => Promise<void>;
  overview: WorkspaceWorktreeListResult | null;
  checkOverview: () => Promise<void>;
  setKeep: (entry: WorktreeEntry, keep: boolean) => Promise<void>;
  entries: WorktreeEntry[];
  totalDiskBytes: number;
  cowSupported: boolean | null;
  fsLabel: string | null;
  warnings: WorktreeWarnings | null;
  loading: boolean;
  error: string | null;
  /** 最近一次按 scope 刷新时的 repo cwd（undefined 表示全局） */
  lastCwd: string | undefined;
  /** 草稿会话正在创建工作树时的状态标志 */
  creatingDraft: boolean;

  refresh: (cwd?: string, allRepos?: boolean) => Promise<WorkspaceWorktreeListResult | null>;
  setCreatingDraft: (creating: boolean) => void;
  openSessionWorktree: (
    params: WorkspaceWorktreeOpenParams,
    sourceRoot: string,
  ) => Promise<WorkspaceWorktreeOpenResult>;
  cleanSessionWorktree: (
    sessionId: string,
    force?: boolean,
    deleteUnmergedBranch?: boolean,
    preserveBranch?: boolean,
  ) => Promise<WorkspaceWorktreeCleanResult>;
  recreateSessionWorktree: (
    sessionId: string,
    switchToMain?: boolean,
  ) => Promise<WorkspaceWorktreeRecreateResult>;
  prepareAction: (
    sessionId: string,
    action: WorktreePrepareDecision,
  ) => Promise<WorkspaceWorktreePrepareActionResult>;
  removeWorktree: (
    repoRoot: string,
    worktreeId: string,
    force?: boolean,
    deleteUnmergedBranch?: boolean,
    preserveBranch?: boolean,
  ) => Promise<WorkspaceWorktreeRemoveResult>;
  runGc: (cwd?: string, allRepos?: boolean) => Promise<WorkspaceWorktreeGcResult>;
};

let overviewVersion = 0;
export const useWorktrees = create<WorktreesState>()((set, get) => ({
  sweep: null,
  sweeping: false,
  dismissSweep: () => set({ sweep: null }),
  swarmCleanup: async (sessionId, action, ids) => {
    const previous = get().sweep;
    if (get().sweeping || !sessionId || !ids.length) return;
    const confirm = action === "confirm";
    if (confirm && (previous?.sessionId !== sessionId || !previous.result.token)) return;
    const selection = confirm && previous ? previous.ids : ids;
    set({ sweeping: true, sweep: null });
    try {
      const result = await rpc.call<WorkspaceSwarmCleanupResult>("workspace/swarm_cleanup", {
        action,
        session_id: sessionId,
        ids: selection,
        token: confirm ? previous?.result.token : undefined,
      });
      set({ sweep: { sessionId, ids: selection, result } });
      if (action !== "preview") await get().refresh(get().lastCwd, get().lastCwd === undefined);
    } finally {
      set({ sweeping: false });
    }
  },
  overview: null,
  checkOverview: async () => {
    const version = ++overviewVersion;
    try {
      const overview = await rpc.call<WorkspaceWorktreeListResult>("workspace/worktree_list", {
        all_repos: true,
      });
      if (version !== overviewVersion) return;
      const prev = get().overview?.warnings?.last_gc_ms;
      set({ overview });
      if (overview.warnings?.last_gc_ms && overview.warnings.last_gc_ms !== prev) {
        void useSessions.getState().refresh();
      }
    } catch {
      // 连接恢复后重新盘点，不以空结果覆盖上次已知的风险。
    }
  },
  setKeep: async (entry, keep) => {
    await rpc.call<WorkspaceWorktreeRemoveResult>("workspace/worktree_remove", {
      repo_root: entry.repo_root,
      worktree_id: entry.id,
      keep,
    });
    void get().refresh(get().lastCwd, get().lastCwd === undefined);
  },
  entries: [],
  totalDiskBytes: 0,
  cowSupported: null,
  fsLabel: null,
  warnings: null,
  loading: false,
  error: null,
  lastCwd: undefined,
  creatingDraft: false,

  refresh: async (cwd, allRepos = false) => {
    set({ loading: true, error: null, lastCwd: allRepos ? undefined : cwd });
    try {
      const result = await rpc.call<WorkspaceWorktreeListResult>("workspace/worktree_list", {
        cwd: cwd || undefined,
        all_repos: allRepos,
      });
      const worktrees = result.worktrees ?? [];
      const warnings = result.warnings ?? null;
      const totalDiskBytes =
        warnings?.total_disk_bytes || worktrees.reduce((sum, entry) => sum + entry.disk_bytes, 0);
      set({
        entries: worktrees,
        totalDiskBytes,
        cowSupported: result.cow_supported ?? null,
        fsLabel: result.fs_label ?? null,
        warnings,
        loading: false,
      });
      if (allRepos) set({ overview: result });
      else void get().checkOverview();
      return result;
    } catch (error) {
      set({
        loading: false,
        error: error instanceof Error ? error.message : String(error),
      });
      return null;
    }
  },

  setCreatingDraft: (creating) => set({ creatingDraft: creating }),

  openSessionWorktree: async (params, sourceRoot) => {
    const result = await rpc.call<WorkspaceWorktreeOpenResult>("workspace/worktree_open", params);
    if (result.outcome === "opened") {
      switchWorktreeFiles(params.session_id, sourceRoot, result.session.cwd);
      syncSessionInfo(result.session);
      void get().checkOverview();
    }
    return result;
  },

  cleanSessionWorktree: async (
    sessionId,
    force = false,
    deleteUnmergedBranch = false,
    preserveBranch = false,
  ) => {
    const result = await rpc.call<WorkspaceWorktreeCleanResult>("workspace/worktree_clean", {
      session_id: sessionId,
      force,
      delete_unmerged_branch: deleteUnmergedBranch,
      preserve_branch: preserveBranch,
    });
    syncSessionInfo(result.session);
    void get().refresh(get().lastCwd, get().lastCwd === undefined);
    return result;
  },

  recreateSessionWorktree: async (sessionId, switchToMain = false) => {
    const result = await rpc.call<WorkspaceWorktreeRecreateResult>("workspace/worktree_recreate", {
      session_id: sessionId,
      switch_to_main: switchToMain,
    });
    syncSessionInfo(result.session);
    void get().refresh(get().lastCwd, get().lastCwd === undefined);
    return result;
  },

  prepareAction: async (sessionId, action) => {
    const result = await rpc.call<WorkspaceWorktreePrepareActionResult>(
      "workspace/worktree_prepare_action",
      { session_id: sessionId, action },
    );
    if (result.deleted) {
      useSessions.getState().remove(sessionId);
    } else if (result.session) {
      syncSessionInfo(result.session);
    }
    void get().refresh(get().lastCwd, get().lastCwd === undefined);
    return result;
  },

  removeWorktree: async (
    repoRoot,
    worktreeId,
    force = false,
    deleteUnmergedBranch = false,
    preserveBranch = false,
  ) => {
    const result = await rpc.call<WorkspaceWorktreeRemoveResult>("workspace/worktree_remove", {
      repo_root: repoRoot,
      worktree_id: worktreeId,
      force,
      delete_unmerged_branch: deleteUnmergedBranch,
      preserve_branch: preserveBranch,
    });
    void get().refresh(get().lastCwd, get().lastCwd === undefined);
    void useSessions.getState().refresh();
    return result;
  },

  runGc: async (cwd, allRepos = false) => {
    const result = await rpc.call<WorkspaceWorktreeGcResult>("workspace/worktree_gc", {
      cwd: cwd || undefined,
      all_repos: allRepos,
      dry_run: false,
      include_unexpired_clean: true,
    });
    void get().refresh(cwd, allRepos);
    void useSessions.getState().refresh();
    return result;
  },
}));

function syncSessionInfo(session: SessionInfo): void {
  useSessions.getState().patch(session);
  useTranscript.getState().mutate(session.id, (view) => {
    view.info = session;
    view.worktreeProgress = null;
  });
}

/** 统计工作树脏文件总数。 */
export function dirtyFileCount(status: GitWorktreeStatus): number {
  return status.staged + status.unstaged + status.untracked + status.conflicted;
}

/** 格式化磁盘字节数为简洁可读单位。 */
export function formatWorktreeBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0
    ? `${Math.round(value)} B`
    : `${value.toFixed(value >= 100 ? 0 : 1)} ${units[unit]}`;
}
