// 会话列表与工作区：工作区 = 会话 cwd 分组，外加用户手动添加的目录。
// 手动目录属于 webui 前端状态，存在 core 侧 web.toml，由 store/prefs.ts 维护。

import { create } from "zustand";
import { notifyStatusTransition } from "@/lib/session-notify";
import { type ResolvedSessionStatus, swarmAlertKeyOf } from "@/lib/session-status";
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
import {
  applyStoredOrder,
  type OrderByCwd,
  type TodoOrderByCwd,
  useSessionMeta,
  waitForSessionMeta,
  workspaceKey,
} from "./session-meta";
import { isViewingSession } from "./tabs";

/** 本地草稿会话的 Worktree 意图：首条消息发送时才向 core 实际创建工作树。 */
export type DraftWorktreeConfig = {
  baseBranch: string;
  remote: boolean;
  branch?: string;
  carryDirty: boolean;
};

/** 首次发送前的本地会话参数。 */
export type DraftSession = {
  planningStrategy?: import("@/protocol/types").PlanStrategy;
  cwd: string;
  model?: string;
  engine: SessionEngine;
  autonomy: SessionAutonomy;
  plan: boolean;
  grill?: GrillIntensity;
  fast: boolean;
  /** 选择「在新工作树中打开」时的目标基线与分支参数。 */
  worktree?: DraftWorktreeConfig;
  /** 仅记录本草稿在当前目录的明确选择；未选择时使用该目录的 sandbox.default_mode。 */
  permission?: SessionPermission;
};

export type Workspace = {
  cwd: string;
  name: string;
  /** 顶层会话（子代理会话挂在父会话的检查面板里） */
  sessions: SessionInfo[];
};

type PendingSend = {
  atMs: number;
  epoch: number;
};

type ListedSession = SessionInfo & {
  /** 同一轮按服务端开始时间排序，避免进度更新或重新加载改变位置。 */
  runningOrder?: { operationId?: string | null; atMs: number };
  /** 发送按最新在前排列，共享同一个 Core 时间；失败只撤回对应的那一次。 */
  optimistic?: { confirmedAtMs: number; sends: PendingSend[]; keepThroughRefresh: number };
};

export type SessionsState = {
  list: ListedSession[];
  /** 已打开但还不在 session/list 里的会话（首条消息持久化前） */
  extra: Record<string, ListedSession>;
  /** 本地空白新会话（未发送首条提示前不写 core，离开即丢弃） */
  draftSession: DraftSession | null;
  /** Core 实时推送的侧栏会话状态摘要，严格按 `(session_id, version)` 单调合并。 */
  statuses: Record<string, SessionStatusSummary>;

  refresh: () => Promise<void>;
  applyStatus: (summary: SessionStatusSummary) => void;
  mergeStatuses: (summaries: SessionStatusSummary[]) => void;
  upsert: (info: SessionInfo, snapshotActive?: boolean) => void;
  /** 手动发送先临时上提；回执决定是否立即撤回或等待 Core 确认活动。 */
  bumpSession: (id: string) => ((outcome: "completed" | "failed") => void) | undefined;
  /** 仅更新列表或 extra 中已存在的会话，不把空会话重新插进侧栏。 */
  patch: (info: SessionInfo) => void;
  patchTitle: (id: string, title: string) => void;
  patchPendingPlans: (id: string, pendingPlans: number) => void;
  remove: (id: string, deleted?: SessionStatusSummary) => void;
  setDraftSession: (draft: DraftSession | null) => void;
};

/** 刷新序号：丢弃晚到的旧 `session/list` 响应，避免覆盖新发送后的列表状态。 */
let refreshSeq = 0;
/** 当前 WebSocket 连接代际：断线重连后递增，防止重启 Core 导致版本号归零时被旧连接摘要阻挡。 */
let statusEpoch = 0;
/** 记录每条状态摘要落库时的连接代际（WeakMap 随对象替换自动回收，且不与测试直接 setState 冲突）。 */
const summaryEpochs = new WeakMap<SessionStatusSummary, number>();
/** 回执本身不改变位置；记录此时已发出的列表请求，避免用其迟到的空闲状态撤回发送。 */
const completedAtRefresh = new WeakMap<PendingSend, number>();

// 摘要不含工作区，也可能来自子代理。合并同一批未知 ID，只用顶层列表确认是否可见。
const missingSessions = new Set<string>();
let discoveryTimer: ReturnType<typeof setTimeout> | undefined;
let discovering = false;
let resumed = false;

export function refreshSessionsOnResume(): void {
  resumed = true;
  scheduleDiscovery();
}

function scheduleDiscovery(): void {
  if (discoveryTimer !== undefined || discovering) return;
  discoveryTimer = setTimeout(async () => {
    discoveryTimer = undefined;
    const state = useSessions.getState();
    const refresh =
      resumed ||
      [...missingSessions].some(
        (id) => state.statuses[id]?.state !== "deleted" && !findSession(state, id),
      );
    missingSessions.clear();
    resumed = false;
    if (!refresh || useConnection.getState().status !== "online") return;
    const epoch = statusEpoch;
    discovering = true;
    await state.refresh().catch(() => undefined);
    if (epoch !== statusEpoch) return;
    discovering = false;
    // 查询途中还可能有其他会话首次落盘，不能被前一份快照吞掉。
    if (resumed || missingSessions.size) scheduleDiscovery();
  }, 150);
}

/** 连接断开时推进状态代际：离线期间保留旧摘要展示，重连后的新摘要不受旧连接版本号阻挡。 */
export function advanceStatusEpoch(): void {
  statusEpoch += 1;
  clearTimeout(discoveryTimer);
  discoveryTimer = undefined;
  discovering = false;
  resumed = false;
  missingSessions.clear();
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
): ListedSession | undefined {
  return state.extra[id] ?? state.list.find((session) => session.id === id);
}

function replaceListed({ list, extra }: SessionsState, next: ListedSession) {
  return extra[next.id]
    ? { extra: { ...extra, [next.id]: next } }
    : { list: list.map((item) => (item.id === next.id ? next : item)) };
}

function withStatusFields(info: ListedSession, summary: SessionStatusSummary): ListedSession {
  const title = summary.title || info.title;
  const pending_plans = summary.pending_plans ?? 0;
  return title === info.title && pending_plans === (info.pending_plans ?? 0)
    ? info
    : { ...info, title, pending_plans };
}

function confirmedAt(session: ListedSession): number {
  return session.optimistic?.confirmedAtMs ?? session.updated_at_ms;
}

type InfoSource = "activeSnapshot" | "idleSnapshot" | "patch";

/** 仅在 Core 时间之间取最大值，旧列表或快照不能覆盖较新的活动。 */
function mergeActivity(
  info: ListedSession,
  previous: ListedSession | undefined,
  status: SessionStatusSummary | undefined,
  source: "list" | "listWithStatus" | "status" | InfoSource,
): ListedSession {
  const confirmedAtMs = Math.max(
    confirmedAt(info),
    previous ? confirmedAt(previous) : 0,
    status?.updated_at_ms ?? 0,
    status?.last_outcome?.finished_at_ms ?? 0,
  );
  const running =
    (status?.state === "running" || status?.state === "waiting_interaction") &&
    summaryEpochs.get(status) === statusEpoch;
  const bump = previous?.optimistic;
  const send = bump?.sends[0];
  let optimistic: ListedSession["optimistic"];
  if (bump && send) {
    const fromList = source === "list" || source === "listWithStatus";
    if (fromList && bump.keepThroughRefresh === refreshSeq) {
      // 请求早于发送或运行快照。只更新失败时要恢复的时间，不能替这次发送确认排序。
      optimistic = { ...bump, confirmedAtMs };
    } else if (confirmedAtMs > bump.confirmedAtMs) {
      // Core 已确认本次新活动，撤掉临时本地时间，恢复使用服务端时间。
    } else if (source === "activeSnapshot") {
      optimistic = { ...bump, keepThroughRefresh: refreshSeq };
    } else if (running || source === "patch") {
      optimistic = bump;
    } else {
      // 同一连接须等请求结束并明确空闲。断线丢失的回执由新连接的列表或快照核实。
      // 列表中沿用的旧空闲摘要不代表本次发送已结束。
      const idle = source === "idleSnapshot" || (source !== "list" && status?.state === "idle");
      const waiting = bump.sends.some((entry) => {
        if (entry.epoch !== statusEpoch) return false;
        const completed = completedAtRefresh.get(entry);
        return !idle || completed === undefined || (fromList && completed === refreshSeq);
      });
      if (waiting) optimistic = bump;
    }
  }
  const updated_at_ms = optimistic?.sends[0].atMs ?? confirmedAtMs;
  let runningOrder = previous?.runningOrder;
  // 拿到开工时间就按服务端时间定位；尚未确认的发送不能把浏览器时间固定为本轮时间。
  if (!running || (optimistic && status.active_operation_started_at_ms == null)) {
    runningOrder = undefined;
  } else if (
    !runningOrder ||
    runningOrder.operationId !== status.active_operation_id ||
    (bump && !optimistic)
  ) {
    runningOrder = {
      operationId: status.active_operation_id,
      atMs: status.active_operation_started_at_ms ?? confirmedAtMs,
    };
  }
  if (
    updated_at_ms === info.updated_at_ms &&
    optimistic === info.optimistic &&
    runningOrder === info.runningOrder
  ) {
    return info;
  }
  const next = { ...info, updated_at_ms };
  if (optimistic) next.optimistic = optimistic;
  else delete next.optimistic;
  if (runningOrder) next.runningOrder = runningOrder;
  else delete next.runningOrder;
  return next;
}

function updateListed(state: SessionsState, incoming: SessionInfo, source: InfoSource) {
  const status = state.statuses[incoming.id];
  if (incoming.parent_session_id || status?.state === "deleted") return state;
  const existing = findSession(state, incoming.id);
  if (!existing && source === "patch") return state;
  const info = mergeActivity(incoming, existing, status, source);
  if (!existing || workspaceKey(existing) !== workspaceKey(info)) {
    useSessionMeta.getState().trackSessions([info]);
  }
  return existing ? replaceListed(state, info) : { extra: { ...state.extra, [info.id]: info } };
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
  session: ListedSession | undefined,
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
  if (!isViewingSession(session.id)) useSessionMeta.getState().markUnread(session.id);
}

export const useSessions = create<SessionsState>()((set, get) => ({
  list: [],
  extra: {},
  draftSession: null,
  statuses: {},

  refresh: async () => {
    const seq = ++refreshSeq;
    const atRequest = get().statuses;
    const epoch = statusEpoch;
    const [result] = await Promise.all([
      rpc.call<SessionListResult>("session/list", {}),
      waitForSessionMeta(),
    ]);
    if (seq !== refreshSeq || epoch !== statusEpoch) return;
    const current = get();
    const previousStatuses = current.statuses;
    const incomingStatuses = result.statuses ?? [];
    const statuses = mergeStatusMap(previousStatuses, incomingStatuses, epoch, true);
    const previousById = new Map(current.list.map((item) => [item.id, item]));
    const extra = { ...current.extra };
    const list: ListedSession[] = [];
    const fromList = (info: ListedSession, known?: ListedSession) => {
      const status = statuses[info.id];
      const previous = previousStatuses[info.id];
      const freshStatus = status && status !== previous;
      if (freshStatus) {
        // 重连时，列表响应也能补上已经观察到开始的工作终态。
        const previousEpoch = previous ? (summaryEpochs.get(previous) ?? epoch) : epoch;
        recordWorkFinished(known ?? info, previous, status, previousEpoch !== epoch);
      } else if (status && status !== atRequest[info.id]) {
        // 列表请求之后到达的推送也可能是该会话首次被发现，不能只保留运行态。
        info = withStatusFields(info, status);
      }
      return mergeActivity(info, known, status, freshStatus ? "listWithStatus" : "list");
    };
    for (const info of result.sessions) {
      const known = previousById.get(info.id) ?? extra[info.id];
      delete extra[info.id];
      if (statuses[info.id]?.state !== "deleted") list.push(fromList(info, known));
    }
    for (const [id, info] of Object.entries(extra)) {
      if (statuses[id]?.state === "deleted") delete extra[id];
      else extra[id] = fromList(info, info);
    }
    const sessions = allSessions({ list, extra });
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
    set({ list, extra, statuses });
  },

  applyStatus: (summary) => {
    const state = get();
    const { statuses } = state;
    const existing = statuses[summary.session_id];
    const existingEpoch = existing ? (summaryEpochs.get(existing) ?? statusEpoch) : statusEpoch;
    const epochChanged = Boolean(existing && existingEpoch !== statusEpoch);
    if (existing && !epochChanged && existing.version > summary.version) return;
    summaryEpochs.set(summary, statusEpoch);
    const id = summary.session_id;
    if (summary.state === "deleted") {
      // 删除时间不是会话活动；保留删除版本，避免迟到的列表或摘要把它重新插入。
      state.remove(id, summary);
      return;
    }
    const nextStatuses = { ...statuses, [id]: summary };
    const known = findSession(state, id);
    // 旁路活动可能保留原终态；仅当各维度确实离开提醒态时清理对应已读记录。
    syncDismissedAlerts(summary.session_id, summary, known?.pending_plans ?? 0);
    recordWorkFinished(known, existing, summary, epochChanged);
    notifyStatusTransition(known, existing, summary, epochChanged);
    if (!known) {
      set({ statuses: nextStatuses });
      // 子代理也有摘要；重试、排队等阶段变化不必反复扫描顶层列表。
      if (
        !existing ||
        epochChanged ||
        (summary.version > existing.version &&
          (summary.state !== existing.state ||
            summary.updated_at_ms !== existing.updated_at_ms ||
            summary.title !== existing.title))
      ) {
        missingSessions.add(id);
        scheduleDiscovery();
      }
      return;
    }
    const next = mergeActivity(withStatusFields(known, summary), known, summary, "status");
    // 只有状态标签变更时，无需重建列表并重新分组排序。
    if (next === known) set({ statuses: nextStatuses });
    else set({ statuses: nextStatuses, ...replaceListed(state, next) });
  },

  mergeStatuses: (summaries) => {
    const next = mergeStatusMap(get().statuses, summaries);
    if (next !== get().statuses) set({ statuses: next });
  },

  upsert: (info, snapshotActive) =>
    set((state) => updateListed(state, info, snapshotActive ? "activeSnapshot" : "idleSnapshot")),

  patch: (info) => set((state) => updateListed(state, info, "patch")),

  bumpSession: (id) => {
    const state = get();
    const session = findSession(state, id);
    if (!session || session.parent_session_id) return;
    const cwd = workspaceKey(session);
    // 临时展示本地发送时间；时钟落后时也要领先本工作区的已知时间。
    const after = (at: number, other: ListedSession) =>
      other.updated_at_ms >= at && workspaceKey(other) === cwd ? other.updated_at_ms + 1 : at;
    const listedAt = state.list.reduce(after, Date.now());
    const updated_at_ms = Object.values(state.extra).reduce(after, listedAt);
    const send: PendingSend = {
      atMs: updated_at_ms,
      epoch: statusEpoch,
    };
    const optimistic = {
      confirmedAtMs: confirmedAt(session),
      keepThroughRefresh: refreshSeq,
      sends: [send, ...(session.optimistic?.sends ?? [])],
    };
    set(replaceListed(state, { ...session, updated_at_ms, optimistic }));
    return (outcome) => {
      if (outcome === "completed") {
        completedAtRefresh.set(send, refreshSeq);
        return;
      }
      // 连接已断开时在途请求可能已送达，交由重连后的列表或快照核实。
      if (send.epoch !== statusEpoch) return;
      const current = get();
      const item = findSession(current, id);
      const pending = item?.optimistic;
      if (!item || !pending?.sends.includes(send)) return;
      const sends = pending.sends.filter((entry) => entry !== send);
      const restored = { ...item, updated_at_ms: sends[0]?.atMs ?? pending.confirmedAtMs };
      if (sends.length) restored.optimistic = { ...pending, sends };
      else delete restored.optimistic;
      set(replaceListed(current, restored));
    };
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

  remove: (id, deleted) => {
    const { list, extra, statuses } = get();
    const inList = list.some((session) => session.id === id);
    if (deleted || inList || id in extra || id in statuses) {
      const nextStatuses = { ...statuses };
      if (deleted) nextStatuses[id] = deleted;
      else delete nextStatuses[id];
      const { [id]: _removed, ...rest } = extra;
      set({
        list: inList ? list.filter((session) => session.id !== id) : list,
        extra: id in extra ? rest : extra,
        statuses: nextStatuses,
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

function compareTies(a: SessionInfo, b: SessionInfo): number {
  if (a.created_at_ms !== b.created_at_ms) return b.created_at_ms - a.created_at_ms;
  if (a.id === b.id) return 0;
  return a.id < b.id ? -1 : 1;
}

function compareRecent(a: SessionInfo, b: SessionInfo): number {
  return b.updated_at_ms - a.updated_at_ms || compareTies(a, b);
}

function sidebarTime(session: ListedSession): number {
  return session.runningOrder?.atMs ?? session.updated_at_ms;
}

function compareSidebar(a: ListedSession, b: ListedSession): number {
  return sidebarTime(b) - sidebarTime(a) || compareTies(a, b);
}

/** 全部顶层会话（list ∪ extra），按更新时间降序。 */
export function allSessions(state: Pick<SessionsState, "list" | "extra">): SessionInfo[] {
  return [...Object.values(state.extra), ...state.list]
    .filter((session) => !session.parent_session_id)
    .sort(compareRecent);
}

/** 在已有顺序上稳定分区，状态变化不需要重新按时间排序。 */
function putFirst(
  sessions: ListedSession[],
  matches: (session: ListedSession) => boolean,
): ListedSession[] {
  const first = sessions.findIndex(matches);
  if (first < 0) return sessions;
  const front = [sessions[first]];
  const rest = sessions.slice(0, first);
  for (let i = first + 1; i < sessions.length; i++) {
    const session = sessions[i];
    if (matches(session)) front.push(session);
    else rest.push(session);
  }
  return front.concat(rest);
}

/** 自动排序时，进行中和未读结果共用一个时间序列。等待用户操作仍属进行中。 */
function isActiveSession(
  session: ListedSession,
  statuses?: ReadonlyMap<string, ResolvedSessionStatus>,
): boolean {
  const status = statuses?.get(session.id);
  return Boolean(session.optimistic || status?.isRunning || status?.isBlocking || status?.isUnread);
}

/** 组内已按 compareSidebar 排序。在 Todo 置顶和手动排序前，取各组最新的活跃会话或最近更新的会话。 */
export function orderWorkspacesByActivity(
  groups: readonly Workspace[],
  statuses: ReadonlyMap<string, ResolvedSessionStatus>,
): Workspace[] {
  return groups
    .map((group) => {
      const active = group.sessions.find((session) => isActiveSession(session, statuses));
      return { group, active: Boolean(active), latest: active ?? group.sessions[0] };
    })
    .sort((a, b) => {
      if (!a.latest) return b.latest ? 1 : 0;
      if (!b.latest) return -1;
      return Number(b.active) - Number(a.active) || compareSidebar(a.latest, b.latest);
    })
    .map(({ group }) => group);
}

export function prioritizeActiveSessions(
  sessions: SessionInfo[],
  statuses: ReadonlyMap<string, ResolvedSessionStatus>,
): SessionInfo[] {
  return putFirst(sessions, (session) => isActiveSession(session, statuses));
}

/** 把手动标记为 Todo 的会话稳定置顶，其余会话保持既有顺序。 */
export function pinTodoSessions(
  sessions: SessionInfo[],
  todos: Readonly<Record<string, true>>,
): SessionInfo[] {
  return putFirst(sessions, (session) => Boolean(todos[session.id]));
}

export type WorkspaceSessionOrderOptions = {
  statuses?: ReadonlyMap<string, ResolvedSessionStatus>;
  todos?: Readonly<Record<string, true>>;
  todoOrder?: readonly string[];
  manualOrder?: OrderByCwd[string];
};

export type OrderedWorkspaceSessions = {
  sessions: ListedSession[];
  todoIds: string[];
  activeIds: ReadonlySet<string>;
  readIds: string[];
  readBaseIds: string[];
};

/** 把暂时位于 Todo 或活跃分区的已手动排序会话按原相对位置插回，不改变可见已读项顺序。 */
function mergeHiddenManualIds(
  readIds: readonly string[],
  manualIds: readonly string[],
  readSet: ReadonlySet<string>,
  liveSet: ReadonlySet<string>,
): string[] {
  let hasHidden = false;
  for (const id of manualIds) {
    if (!readSet.has(id) && liveSet.has(id)) {
      hasHidden = true;
      break;
    }
  }
  if (!hasHidden) return [...readIds];
  const result = [...readIds];
  for (let i = manualIds.length - 1; i >= 0; i--) {
    const id = manualIds[i];
    if (readSet.has(id) || !liveSet.has(id)) continue;
    let insertAt = result.length;
    for (let j = i + 1; j < manualIds.length; j++) {
      const anchor = result.indexOf(manualIds[j]);
      if (anchor >= 0) {
        insertAt = anchor;
        break;
      }
    }
    result.splice(insertAt, 0, id);
  }
  return result;
}

/**
 * 在已按 `compareSidebar` 降序排列的同工作区会话上应用三层严格排序：
 * 1. Todo 分区（有手动 Todo 顺序时优先沿用，否则活跃/未读优先 + 时间降序）
 * 2. 活跃/未读分区（运行中、阻塞等待、未读结果、发送中，始终按时间降序混排）
 * 3. 已读普通分区（启用手动排序时套用手动顺序，否则按时间降序）
 */
export function orderWorkspaceSessions(
  recent: readonly ListedSession[],
  { statuses, todos, todoOrder, manualOrder }: WorkspaceSessionOrderOptions,
): OrderedWorkspaceSessions {
  const todoBucket: ListedSession[] = [];
  const activeBucket: ListedSession[] = [];
  const readBucket: ListedSession[] = [];
  const activeIds = new Set<string>();
  const liveIds = new Set<string>();

  for (const session of recent) {
    liveIds.add(session.id);
    if (todos?.[session.id]) {
      todoBucket.push(session);
    } else if (isActiveSession(session, statuses)) {
      activeBucket.push(session);
      activeIds.add(session.id);
    } else {
      readBucket.push(session);
    }
  }

  const orderedTodos = todoOrder?.length
    ? applyStoredOrder(todoBucket, todoOrder, (session) => session.id)
    : statuses
      ? prioritizeActiveSessions(todoBucket, statuses)
      : todoBucket;
  const orderedRead = manualOrder?.manual
    ? applyStoredOrder(readBucket, manualOrder.ids, (session) => session.id)
    : readBucket;
  const readIds = orderedRead.map((session) => session.id);
  const readBaseIds = manualOrder?.manual
    ? mergeHiddenManualIds(readIds, manualOrder.ids, new Set(readIds), liveIds)
    : readIds;

  return {
    sessions: [...orderedTodos, ...activeBucket, ...orderedRead],
    todoIds: orderedTodos.map((session) => session.id),
    activeIds,
    readIds,
    readBaseIds,
  };
}

/**
 * 按所属主仓库 / 工作目录分组（受管工作树会话归并到主仓库 `worktree.repo_root` 下）。
 * 手动添加的目录即使还没有会话也列出；搜索时保留标题、路径或工作树分支命中的会话。
 */
export function groupWorkspaces(
  sessions: SessionInfo[],
  extraDirs: string[],
  query = "",
  orderByCwd: OrderByCwd = {},
  workspaceOrder: readonly string[] = [],
  recentWorkspaces: readonly string[] = [],
  todos?: Readonly<Record<string, true>>,
  todoOrderByCwd: TodoOrderByCwd = {},
): Workspace[] {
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
    ensure(workspaceKey(session)).sessions.push(session);
  }

  for (const group of groups.values()) {
    const recent: ListedSession[] = group.sessions.sort(compareSidebar);
    const manualOrder = orderByCwd[group.cwd];
    const todoOrder = todoOrderByCwd[group.cwd];
    group.sessions =
      manualOrder?.manual || todos || todoOrder?.length
        ? orderWorkspaceSessions(recent, { todos, todoOrder, manualOrder }).sessions
        : recent;
  }

  const byCwd = (group: Workspace) => group.cwd;
  const stableOrder = applyStoredOrder([...groups.values()], recentWorkspaces, byCwd, "last");
  return filterWorkspaces(applyStoredOrder(stableOrder, workspaceOrder, byCwd, "last"), query);
}

/** 在完整顺序上筛选，避免只命中部分手动排序条目时改变它们和新会话的相对位置。 */
export function filterWorkspaces(groups: Workspace[], query: string): Workspace[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return groups;
  const visible: Workspace[] = [];
  for (const group of groups) {
    if (group.cwd.toLowerCase().includes(needle)) {
      visible.push(group);
      continue;
    }
    const sessions = group.sessions.filter(
      (session) =>
        session.title.toLowerCase().includes(needle) ||
        session.cwd.toLowerCase().includes(needle) ||
        session.worktree?.branch?.toLowerCase().includes(needle),
    );
    if (sessions.length) visible.push({ ...group, sessions });
  }
  return visible;
}

export function workspaceName(cwd: string): string {
  return cwd.split(/[\\/]/).filter(Boolean).at(-1) ?? cwd;
}

export { workspaceKey };
