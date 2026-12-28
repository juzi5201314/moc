// 会话列表与工作区：工作区 = 会话 cwd 分组，外加用户手动添加的目录。
// 手动目录属于 webui 前端状态，存在 core 侧 web.toml，由 store/prefs.ts 维护。

import { create } from "zustand";
import { notifyStatusTransition } from "@/lib/session-notify";
import { swarmAlertKeyOf } from "@/lib/session-status";
import { rpc } from "@/protocol/client";
import type {
  GrillIntensity,
  SessionAutonomy,
  SessionEngine,
  SessionInfo,
  SessionListResult,
  SessionPermission,
  SessionStatusSummary,
} from "@/protocol/types";
import { pruneComposerDrafts } from "./composer-persist";
import { useConnection } from "./connection";
import { usePrefs } from "./prefs";
import { applyStoredOrder, useSessionMeta, waitForSessionMeta, workspaceKey } from "./session-meta";
import { isViewingSession } from "./tabs";

/** 本地草稿会话的 Worktree 意图：首条消息发送时才向 core 实际创建工作树。 */
export type DraftWorktreeConfig = {
  baseBranch: string;
  remote: boolean;
  branch?: string;
  carryDirty: boolean;
};

/** 本地草稿会话的参数；权限默认取上次记忆（初始 `full`），不存在 Default 态。 */
export type DraftSession = {
  cwd: string;
  model?: string;
  engine: SessionEngine;
  autonomy: SessionAutonomy;
  plan: boolean;
  grill?: GrillIntensity;
  fast: boolean;
  permission: SessionPermission;
  /** 本草稿是否已被用户显式切过权限；未切过时随 web.toml 读回同步更新。 */
  permissionTouched?: boolean;
  /** 选择「在新工作树中打开」时的目标基线与分支参数。 */
  worktree?: DraftWorktreeConfig;
};

export type Workspace = {
  cwd: string;
  name: string;
  /** 顶层会话（子代理会话挂在父会话的检查面板里） */
  sessions: SessionInfo[];
};

export type SessionsState = {
  list: SessionInfo[];
  /** 已打开但还不在 session/list 里的会话（首条消息持久化前） */
  extra: Record<string, SessionInfo>;
  /** 本地空白新会话（未发送首条提示前不写 core，离开即丢弃） */
  draftSession: DraftSession | null;
  /** Core 实时推送的侧栏会话状态摘要，严格按 `(session_id, version)` 单调合并。 */
  statuses: Record<string, SessionStatusSummary>;

  refresh: () => Promise<void>;
  applyStatus: (summary: SessionStatusSummary) => void;
  mergeStatuses: (summaries: SessionStatusSummary[]) => void;
  upsert: (info: SessionInfo) => void;
  bumpSession: (id: string) => void;
  /** 仅更新列表或 extra 中已存在的会话，不把空会话重新插进侧栏。 */
  patch: (info: SessionInfo) => void;
  patchTitle: (id: string, title: string) => void;
  patchPendingPlans: (id: string, pendingPlans: number) => void;
  remove: (id: string) => void;
  setDraftSession: (draft: DraftSession | null) => void;
};

/** 刷新序号：丢弃晚到的旧 `session/list` 响应，避免覆盖新发送后的列表状态。 */
let refreshSeq = 0;
/** 当前 WebSocket 连接代际：断线重连后递增，防止重启 Core 导致版本号归零时被旧连接摘要阻挡。 */
let statusEpoch = 0;
/** 记录每条状态摘要落库时的连接代际（WeakMap 随对象替换自动回收，且不与测试直接 setState 冲突）。 */
const summaryEpochs = new WeakMap<SessionStatusSummary, number>();

/** 连接断开时推进状态代际：离线期间保留旧摘要展示，重连后的新摘要不受旧连接版本号阻挡。 */
export function advanceStatusEpoch(): void {
  statusEpoch += 1;
}

function mergeStatusMap(
  current: Record<string, SessionStatusSummary>,
  incoming: SessionStatusSummary[],
  epoch = statusEpoch,
  pruneStale = false,
): Record<string, SessionStatusSummary> {
  let next: Record<string, SessionStatusSummary> | null = null;
  if (pruneStale) {
    for (const [id, existing] of Object.entries(current)) {
      const existingEpoch = summaryEpochs.get(existing) ?? epoch;
      if (existingEpoch < epoch) {
        next ??= { ...current };
        delete next[id];
      }
    }
  }
  for (const summary of incoming) {
    const existing = (next ?? current)[summary.session_id];
    const existingEpoch = existing ? (summaryEpochs.get(existing) ?? epoch) : epoch;
    if (existing && existingEpoch === epoch && existing.version > summary.version) continue;
    summaryEpochs.set(summary, epoch);
    next ??= { ...current };
    next[summary.session_id] = summary;
  }
  return next ?? current;
}

function findSession(
  state: Pick<SessionsState, "list" | "extra">,
  id: string,
): SessionInfo | undefined {
  return state.extra[id] ?? state.list.find((session) => session.id === id);
}

/** 各一次性提醒维度离开提醒态时清理旧消隐记录，确保后续新提醒能够重新显现。 */
function syncDismissedAlerts(
  sessionId: string,
  summary: SessionStatusSummary | undefined,
  fallbackPendingPlans: number,
): void {
  const clearOutcome = !summary?.last_outcome;
  const clearSwarm = !swarmAlertKeyOf(summary?.swarm);
  const effectivePlans = summary?.pending_plans ?? fallbackPendingPlans;
  const clearPlan = effectivePlans <= 0 && summary?.waiting_kind !== "plan";
  if (clearOutcome || clearSwarm || clearPlan) {
    useSessionMeta.getState().clearDismissedAlerts(sessionId, {
      outcome: clearOutcome,
      swarm: clearSwarm,
      plan: clearPlan,
    });
  }
}

function recordWorkFinished(
  session: SessionInfo | undefined,
  previous: SessionStatusSummary | undefined,
  current: SessionStatusSummary,
  epochChanged = false,
): void {
  if (
    !session ||
    session.parent_session_id ||
    !previous ||
    (!epochChanged && previous.version >= current.version) ||
    (previous.active_operation_kind !== "prompt" && previous.active_operation_kind !== "retry") ||
    previous.active_operation_id === current.active_operation_id ||
    current.state === "deleted"
  ) {
    return;
  }

  // 全局摘要也覆盖已离开或从未打开的顶层会话。
  const meta = useSessionMeta.getState();
  meta.bumpSession(workspaceKey(session), session.id);
  if (!isViewingSession(session.id)) meta.markUnread(session.id);
}

export const useSessions = create<SessionsState>()((set, get) => ({
  list: [],
  extra: {},
  draftSession: null,
  statuses: {},

  refresh: async () => {
    const seq = ++refreshSeq;
    const epoch = statusEpoch;
    const [result] = await Promise.all([
      rpc.call<SessionListResult>("session/list", {}),
      waitForSessionMeta(),
    ]);
    if (seq !== refreshSeq || epoch !== statusEpoch) return;
    const listed = new Set(result.sessions.map((session) => session.id));
    const extra = Object.fromEntries(Object.entries(get().extra).filter(([id]) => !listed.has(id)));
    const previousStatuses = get().statuses;
    const incomingStatuses = result.statuses ?? [];
    const statuses = mergeStatusMap(previousStatuses, incomingStatuses, epoch, true);
    const sessions = allSessions({ list: result.sessions, extra });
    const byId = new Map(sessions.map((session) => [session.id, session]));
    const meta = useSessionMeta.getState();
    const defaultWorkspace = useConnection.getState().config?.default_workspace;
    const prefs = usePrefs.getState();
    const keepWorkspaces = prefs.loaded
      ? [...(prefs.workspaces ?? []), ...(defaultWorkspace ? [defaultWorkspace] : [])]
      : undefined;
    // 服务端列表和本地尚未持久化的 extra 共同决定哪些会话需要保留侧栏记录。
    meta.prune(
      new Map(sessions.map((session) => [session.id, workspaceKey(session)])),
      keepWorkspaces,
    );
    meta.trackSessions(sessions);
    for (const session of sessions) {
      syncDismissedAlerts(session.id, statuses[session.id], session.pending_plans ?? 0);
    }
    pruneComposerDrafts(new Set(sessions.map((session) => session.id)));
    set({ list: result.sessions, extra, statuses });
    // 重连时，列表响应也能补上已经观察到开始的工作终态。
    for (const summary of incomingStatuses) {
      if (statuses[summary.session_id] === summary) {
        const previous = previousStatuses[summary.session_id];
        const previousEpoch = previous ? (summaryEpochs.get(previous) ?? epoch) : epoch;
        recordWorkFinished(
          byId.get(summary.session_id),
          previous,
          summary,
          previousEpoch !== epoch,
        );
      }
    }
  },

  applyStatus: (summary) => {
    const { statuses, list, extra } = get();
    const existing = statuses[summary.session_id];
    const existingEpoch = existing ? (summaryEpochs.get(existing) ?? statusEpoch) : statusEpoch;
    const epochChanged = Boolean(existing && existingEpoch !== statusEpoch);
    if (existing && !epochChanged && existing.version > summary.version) return;
    summaryEpochs.set(summary, statusEpoch);
    const nextStatuses = { ...statuses, [summary.session_id]: summary };
    const patchInfo = (session: SessionInfo): SessionInfo => ({
      ...session,
      ...(summary.title ? { title: summary.title } : {}),
      ...(summary.updated_at_ms
        ? { updated_at_ms: Math.max(session.updated_at_ms, summary.updated_at_ms) }
        : {}),
      pending_plans: summary.pending_plans,
    });
    const listed = list.find((session) => session.id === summary.session_id);
    const known = listed ?? extra[summary.session_id];
    // 旁路活动可能保留原终态；仅当各维度确实离开提醒态时清理对应已读记录。
    syncDismissedAlerts(summary.session_id, summary, known?.pending_plans ?? 0);
    recordWorkFinished(known, existing, summary, epochChanged);
    notifyStatusTransition(known, existing, summary, epochChanged);
    if (listed) {
      set({
        statuses: nextStatuses,
        list: list.map((session) =>
          session.id === summary.session_id ? patchInfo(session) : session,
        ),
      });
    } else if (extra[summary.session_id]) {
      set({
        statuses: nextStatuses,
        extra: { ...extra, [summary.session_id]: patchInfo(extra[summary.session_id]) },
      });
    } else {
      set({ statuses: nextStatuses });
    }
  },

  mergeStatuses: (summaries) => {
    const next = mergeStatusMap(get().statuses, summaries);
    if (next !== get().statuses) set({ statuses: next });
  },

  upsert: (info) => {
    if (info.parent_session_id) return;
    const { list, extra } = get();
    const existing = findSession({ list, extra }, info.id);
    if (!existing || workspaceKey(existing) !== workspaceKey(info)) {
      useSessionMeta.getState().trackSessions([info]);
    }
    if (existing && !extra[info.id]) {
      set({ list: list.map((session) => (session.id === info.id ? info : session)) });
    } else {
      set({ extra: { ...extra, [info.id]: info } });
    }
  },

  bumpSession: (id) => {
    const session = findSession(get(), id);
    if (session && !session.parent_session_id) {
      useSessionMeta.getState().bumpSession(workspaceKey(session), id);
    }
  },

  patch: (info) => {
    if (info.parent_session_id) return;
    const { list, extra } = get();
    const existing = findSession({ list, extra }, info.id);
    if (!existing) return;
    if (workspaceKey(existing) !== workspaceKey(info)) {
      useSessionMeta.getState().trackSessions([info]);
    }
    if (!extra[info.id]) {
      set({ list: list.map((session) => (session.id === info.id ? info : session)) });
    } else {
      set({ extra: { ...extra, [info.id]: info } });
    }
  },

  patchTitle: (id, title) => {
    const { list, extra } = get();
    if (list.some((session) => session.id === id)) {
      set({
        list: list.map((session) => (session.id === id ? { ...session, title } : session)),
      });
    } else if (extra[id]) {
      set({ extra: { ...extra, [id]: { ...extra[id], title } } });
    }
  },

  patchPendingPlans: (id, pendingPlans) => {
    if (pendingPlans <= 0) {
      useSessionMeta.getState().clearDismissedAlerts(id, { plan: true });
    }
    const { list, extra } = get();
    if (list.some((session) => session.id === id)) {
      set({
        list: list.map((session) =>
          session.id === id ? { ...session, pending_plans: pendingPlans } : session,
        ),
      });
    } else if (extra[id]) {
      set({ extra: { ...extra, [id]: { ...extra[id], pending_plans: pendingPlans } } });
    }
  },

  remove: (id) => {
    const { list, extra, statuses } = get();
    const inList = list.some((session) => session.id === id);
    const inExtra = id in extra;
    const inStatus = id in statuses;
    if (inList || inExtra || inStatus) {
      const { [id]: _removed, ...rest } = extra;
      const { [id]: _removedStatus, ...restStatuses } = statuses;
      set({
        list: inList ? list.filter((session) => session.id !== id) : list,
        extra: rest,
        statuses: restStatuses,
      });
    }
    useSessionMeta.getState().removeSession(id);
  },

  setDraftSession: (draft) => set({ draftSession: draft }),
}));

// 先监听 `session/status_updated`，再与 `session/list` 按 `(session_id, version)` 合并。
rpc.on("session/status_updated", (summary) => {
  useSessions.getState().applyStatus(summary);
});

/** 全部顶层会话（list ∪ extra），按更新时间降序。 */
export function allSessions(state: Pick<SessionsState, "list" | "extra">): SessionInfo[] {
  return [...Object.values(state.extra), ...state.list]
    .filter((session) => !session.parent_session_id)
    .sort((a, b) => b.updated_at_ms - a.updated_at_ms);
}

/** 把手动标记为 Todo 的会话稳定置顶，其余会话保持既有顺序。 */
export function pinTodoSessions(
  sessions: SessionInfo[],
  todos: Readonly<Record<string, true>>,
): SessionInfo[] {
  let hasTodo = false;
  for (const session of sessions) {
    if (todos[session.id]) {
      hasTodo = true;
      break;
    }
  }
  if (!hasTodo) return sessions;
  const pinned: SessionInfo[] = [];
  const rest: SessionInfo[] = [];
  for (const session of sessions) {
    if (todos[session.id]) pinned.push(session);
    else rest.push(session);
  }
  return [...pinned, ...rest];
}

/**
 * 按所属主仓库 / 工作目录分组（受管工作树会话归并到主仓库 `worktree.repo_root` 下）。
 * 手动添加的目录即使还没有会话也列出；搜索时保留标题、路径或工作树分支命中的会话。
 */
export function groupWorkspaces(
  sessions: SessionInfo[],
  extraDirs: string[],
  query = "",
  orderByCwd: Record<string, string[]> = {},
  workspaceOrder: readonly string[] = [],
  recentWorkspaces: readonly string[] = [],
  todos: Readonly<Record<string, true>> = {},
): Workspace[] {
  const needle = query.trim().toLowerCase();
  const groups = new Map<string, Workspace>();
  const ensure = (cwd: string) => {
    let group = groups.get(cwd);
    if (!group) {
      group = { cwd, name: workspaceName(cwd), sessions: [] };
      groups.set(cwd, group);
    }
    return group;
  };

  for (const cwd of extraDirs) if (cwd) ensure(cwd);
  for (const session of sessions) {
    if (session.parent_session_id) continue;
    const key = workspaceKey(session);
    if (
      needle &&
      !session.title.toLowerCase().includes(needle) &&
      !session.cwd.toLowerCase().includes(needle) &&
      !key.toLowerCase().includes(needle) &&
      !(session.worktree?.branch?.toLowerCase().includes(needle) ?? false)
    ) {
      continue;
    }
    const group = ensure(key);
    group.sessions.push(session);
  }

  for (const group of groups.values()) {
    const ordered = applyStoredOrder(
      group.sessions,
      orderByCwd[group.cwd],
      (session) => session.id,
    );
    group.sessions = pinTodoSessions(ordered, todos);
  }

  const visible = [...groups.values()].filter(
    (group) => !needle || group.sessions.length > 0 || group.cwd.toLowerCase().includes(needle),
  );
  const byCwd = (group: Workspace) => group.cwd;
  const stableOrder = applyStoredOrder(visible, recentWorkspaces, byCwd, "last");
  return applyStoredOrder(stableOrder, workspaceOrder, byCwd, "last");
}

export function workspaceName(cwd: string): string {
  return cwd.split(/[\\/]/).filter(Boolean).at(-1) ?? cwd;
}

export { workspaceKey };
