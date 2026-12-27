// 会话侧栏视图元数据：会话顺序、工作区稳定顺序与手动排序、未读会话标记。
// 属于浏览器本地视图态（与 tabs / layout 同层），持久化在 localStorage。

import { create } from "zustand";
import type { SessionInfo } from "@/protocol/types";

export const SESSION_ORDER_KEY = "moc-web-session-order";
export const SESSION_UNREAD_KEY = "moc-web-session-unread";
export const SESSION_TODO_KEY = "moc-web-session-todo";
export const SESSION_DISMISSED_OUTCOME_KEY = "moc-web-session-dismissed-outcome";
export const WORKSPACE_ORDER_KEY = "moc-web-workspace-order";
export const RECENT_WORKSPACES_KEY = "moc-web-recent-workspaces";

export type DropEdge = "before" | "after";

type OrderByCwd = Record<string, string[]>;
type UnreadMap = Record<string, true>;
type TodoMap = Record<string, true>;

/** 单会话已读或手动消隐的一次性提醒指纹（按维度独立存储，避免叠加提醒互相覆盖）。 */
export type DismissedSessionAlerts = {
  /** 主操作终态指纹（failed / suspended / stopped_* / cancelled）。 */
  outcome?: string;
  /** 终态归一化类别（配合 `outcomeAtMs` 兼容重启冷扫描缺失 `operation_id`）。 */
  outcomeKind?: string;
  /** 记录终态消隐时的会话时间戳上界。 */
  outcomeAtMs?: number;
  /** 蜂群一次性提醒指纹（pending / interrupted / paused）。 */
  swarm?: string;
  /** 待审阅计划提醒指纹（waiting_plan）。 */
  plan?: string;
};

export type DismissedAlertClearMask = {
  outcome?: boolean;
  swarm?: boolean;
  plan?: boolean;
};

type DismissedAlertMap = Record<string, DismissedSessionAlerts>;

function sanitizeIds(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const out: string[] = [];
  for (const item of raw) {
    if (typeof item !== "string" || !item || item === "draft-session" || seen.has(item)) continue;
    seen.add(item);
    out.push(item);
  }
  return out;
}

function loadOrder(): OrderByCwd {
  try {
    const raw = localStorage.getItem(SESSION_ORDER_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: OrderByCwd = {};
    for (const [cwd, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!cwd) continue;
      const ids = sanitizeIds(value);
      if (ids.length > 0) out[cwd] = ids;
    }
    return out;
  } catch {
    return {};
  }
}

function loadWorkspaceOrder(): string[] {
  try {
    const raw = localStorage.getItem(WORKSPACE_ORDER_KEY);
    const cwds = sanitizeIds(raw ? JSON.parse(raw) : null);
    return cwds.length > 1 ? cwds : [];
  } catch {
    return [];
  }
}

function persistWorkspaceOrder(cwds: readonly string[]): void {
  try {
    if (cwds.length <= 1) {
      localStorage.removeItem(WORKSPACE_ORDER_KEY);
    } else {
      localStorage.setItem(WORKSPACE_ORDER_KEY, JSON.stringify(cwds));
    }
  } catch {
    // 隐私模式或配额受限时忽略持久化失败，仅影响刷新后的恢复
  }
}

function loadRecentWorkspaces(): string[] {
  try {
    return sanitizeIds(JSON.parse(localStorage.getItem(RECENT_WORKSPACES_KEY) ?? "null"));
  } catch {
    return [];
  }
}

function persistRecentWorkspaces(cwds: string[]): void {
  try {
    localStorage.setItem(RECENT_WORKSPACES_KEY, JSON.stringify(cwds));
  } catch {
    // 隐私模式或配额受限时仅保留内存顺序。
  }
}

function loadIdMap(key: string): Record<string, true> {
  try {
    const raw = localStorage.getItem(key);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    const ids = sanitizeIds(parsed);
    const out: Record<string, true> = {};
    for (const id of ids) out[id] = true;
    return out;
  } catch {
    return {};
  }
}

function loadUnread(): UnreadMap {
  return loadIdMap(SESSION_UNREAD_KEY);
}

function loadTodos(): TodoMap {
  return loadIdMap(SESSION_TODO_KEY);
}

function normalizeSwarmAlertKey(raw: string): string {
  // 兼容旧版 localStorage 中带 `:paused` 后缀的中断指纹，升级后不重复弹出。
  if (raw.startsWith("swarm:interrupted:") && raw.endsWith(":paused")) {
    return raw.slice(0, -":paused".length);
  }
  return raw;
}

function normalizeDismissedAlerts(raw: unknown): DismissedSessionAlerts | null {
  if (typeof raw === "string") {
    return raw ? { outcome: raw } : null;
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  const out: DismissedSessionAlerts = {};
  if (typeof record.outcome === "string" && record.outcome) {
    out.outcome = record.outcome;
    if (typeof record.outcomeKind === "string" && record.outcomeKind) {
      out.outcomeKind = record.outcomeKind;
    }
    if (
      typeof record.outcomeAtMs === "number" &&
      Number.isFinite(record.outcomeAtMs) &&
      record.outcomeAtMs >= 0
    ) {
      out.outcomeAtMs = record.outcomeAtMs;
    }
  }
  if (typeof record.swarm === "string" && record.swarm) {
    out.swarm = normalizeSwarmAlertKey(record.swarm);
  }
  if (typeof record.plan === "string" && record.plan) out.plan = record.plan;
  return out.outcome || out.swarm || out.plan ? out : null;
}

function loadDismissedAlerts(): DismissedAlertMap {
  try {
    const raw = localStorage.getItem(SESSION_DISMISSED_OUTCOME_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : null;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: DismissedAlertMap = {};
    for (const [id, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!id || id === "draft-session") continue;
      const normalized = normalizeDismissedAlerts(value);
      if (normalized) out[id] = normalized;
    }
    return out;
  } catch {
    return {};
  }
}

function persistOrder(orderByCwd: OrderByCwd): void {
  try {
    if (Object.keys(orderByCwd).length === 0) {
      localStorage.removeItem(SESSION_ORDER_KEY);
    } else {
      localStorage.setItem(SESSION_ORDER_KEY, JSON.stringify(orderByCwd));
    }
  } catch {
    // 隐私模式或配额受限时忽略持久化失败，仅影响刷新后的恢复
  }
}

function persistIdMap(key: string, map: Record<string, true>): void {
  try {
    const ids = Object.keys(map);
    if (ids.length === 0) {
      localStorage.removeItem(key);
    } else {
      localStorage.setItem(key, JSON.stringify(ids));
    }
  } catch {
    // 隐私模式或配额受限时忽略持久化失败，仅影响刷新后的恢复
  }
}

function persistUnread(unread: UnreadMap): void {
  persistIdMap(SESSION_UNREAD_KEY, unread);
}

function persistTodos(todos: TodoMap): void {
  persistIdMap(SESSION_TODO_KEY, todos);
}

function persistDismissedAlerts(dismissed: DismissedAlertMap): void {
  try {
    if (Object.keys(dismissed).length === 0) {
      localStorage.removeItem(SESSION_DISMISSED_OUTCOME_KEY);
    } else {
      localStorage.setItem(SESSION_DISMISSED_OUTCOME_KEY, JSON.stringify(dismissed));
    }
  } catch {
    // 隐私模式或配额受限时忽略持久化失败，仅影响刷新后的恢复
  }
}

function mergeDismissedAlerts(
  current: DismissedSessionAlerts | undefined,
  incoming: DismissedSessionAlerts | string | null | undefined,
): DismissedSessionAlerts | undefined {
  const normalized = normalizeDismissedAlerts(incoming);
  if (!normalized) return current;
  let changed = !current;
  const next: DismissedSessionAlerts = current ? { ...current } : {};

  if (normalized.outcome) {
    if (
      next.outcome !== normalized.outcome ||
      next.outcomeKind !== normalized.outcomeKind ||
      next.outcomeAtMs !== normalized.outcomeAtMs
    ) {
      next.outcome = normalized.outcome;
      if (normalized.outcomeKind) next.outcomeKind = normalized.outcomeKind;
      else delete next.outcomeKind;
      if (normalized.outcomeAtMs !== undefined) next.outcomeAtMs = normalized.outcomeAtMs;
      else delete next.outcomeAtMs;
      changed = true;
    }
  }
  if (normalized.swarm && next.swarm !== normalized.swarm) {
    next.swarm = normalized.swarm;
    changed = true;
  }
  if (normalized.plan && next.plan !== normalized.plan) {
    next.plan = normalized.plan;
    changed = true;
  }
  return changed ? next : current;
}

/** 按保存的 ID 顺序排列条目，未记录的条目保留传入时的相对顺序。 */
export function applyStoredOrder<T>(
  items: T[],
  order: readonly string[] | undefined,
  keyOf: (item: T) => string,
  unranked: "first" | "last" = "first",
): T[] {
  if (!order?.length || items.length <= 1) return items;
  const remaining = new Map(items.map((item) => [keyOf(item), item]));
  const ranked: T[] = [];
  for (const id of order) {
    const item = remaining.get(id);
    if (item === undefined) continue;
    ranked.push(item);
    remaining.delete(id);
    if (remaining.size === 0) return ranked;
  }
  if (ranked.length === 0) return items;
  return unranked === "first"
    ? [...remaining.values(), ...ranked]
    : [...ranked, ...remaining.values()];
}

/**
 * 将 `fromId` 移至 `targetId` 的前/后侧；若结果位置无变化则返回 `null`。
 */
export function moveSessionId(
  ids: readonly string[],
  fromId: string,
  targetId: string,
  edge: DropEdge,
): string[] | null {
  if (fromId === targetId) return null;
  const fromIndex = ids.indexOf(fromId);
  const targetIndex = ids.indexOf(targetId);
  if (fromIndex < 0 || targetIndex < 0) return null;

  const rawInsert = edge === "before" ? targetIndex : targetIndex + 1;
  const insertAt = fromIndex < rawInsert ? rawInsert - 1 : rawInsert;
  if (insertAt === fromIndex) return null;

  const next = [...ids];
  next.splice(fromIndex, 1);
  next.splice(insertAt, 0, fromId);
  return next;
}

/**
 * 在同分区（Todo 置顶区 / 常规区）内重排会话，并把变动写回未置顶的基础顺序：
 * - 跨分区拖动返回 `null`（Todo 会话固定在常规会话之上）；
 * - 同分区视觉位置不变返回 `null`，避免出现无效落点线；
 * - 仅将源会话移至目标相邻位置，不牵动其他会话的相对顺序。
 */
export function moveSessionIdInGroup(
  baseIds: readonly string[],
  todos: Readonly<Record<string, true>>,
  fromId: string,
  targetId: string,
  edge: DropEdge,
): string[] | null {
  const fromTodo = Boolean(todos[fromId]);
  if (fromTodo !== Boolean(todos[targetId])) return null;
  const zoneIds = baseIds.filter((id) => Boolean(todos[id]) === fromTodo);
  if (!moveSessionId(zoneIds, fromId, targetId, edge)) return null;
  return moveSessionId(baseIds, fromId, targetId, edge);
}

function sameList(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

function moveToFront(ids: readonly string[], id: string): string[] {
  return [id, ...ids.filter((item) => item !== id)];
}

export type SessionMetaState = {
  /** 各工作区已见过的会话顺序；拖拽和明确的活动事件可以调整。 */
  orderByCwd: OrderByCwd;
  /** 工作停止后用户尚未查看过的会话 ID 集合（对象形态便于按单条做 O(1) 订阅）。 */
  unread: UnreadMap;
  /** 用户手动标记为蓝色 Todo（后续待跟进）的会话 ID 集合。 */
  todos: TodoMap;
  /** 已读或通过「标为已完成 / Todo」消隐的一次性提醒指纹（按维度独立记录）。 */
  dismissedAlerts: DismissedAlertMap;
  /** 用户手动排过序的工作区 cwd 顺序；未记录的工作区追加到末尾。 */
  workspaceOrder: string[];
  /** 工作区首次出现时的稳定顺序；保留原字段名与存储键以兼容已有数据。 */
  recentWorkspaces: string[];

  reorder: (
    cwd: string,
    currentIds: readonly string[],
    fromId: string,
    targetId: string,
    edge: DropEdge,
  ) => void;
  reorderWorkspaces: (
    currentCwds: readonly string[],
    fromCwd: string,
    targetCwd: string,
    edge: DropEdge,
  ) => void;
  resetWorkspaceOrder: () => void;
  markUnread: (sessionId: string) => void;
  /** 清除未读，并消隐已查看的当次一次性提醒，不改变手动 Todo 与实时等待。 */
  markRead: (sessionId: string, dismiss?: DismissedSessionAlerts | string | null) => void;
  /** 将会话手动设为蓝色 Todo 状态；若传入当前一次性提醒快照则一并消隐。 */
  markTodo: (sessionId: string, dismiss?: DismissedSessionAlerts | string | null) => void;
  /** 将会话手动标为已完成：清除 Todo、未读，并消隐当前一次性提醒（新事件会重新显现）。 */
  markDone: (sessionId: string, dismiss?: DismissedSessionAlerts | string | null) => void;
  /** 对应维度离开提醒态或开启新一轮运行时，清理陈旧消隐记录，允许后续新提醒再次显现。 */
  clearDismissedAlerts: (sessionId: string, mask?: DismissedAlertClearMask) => void;
  removeSession: (sessionId: string) => void;
  /** 按传入顺序纳入新发现的顶层会话及其目录，保持已记录条目的相对顺序。 */
  trackSessions: (sessions: readonly SessionInfo[]) => void;
  /** 已显示的空工作区也占据稳定位置，不随会话活动改变。 */
  trackEmptyWorkspaces: (cwds: readonly string[]) => void;
  /** 发出用户消息或工作结束时，仅上提工作区内的会话。 */
  bumpSession: (cwd: string, sessionId: string) => void;
  /** 用服务端权威存活会话集做 GC 裁剪，清理已删除或迁移目录的陈旧记录。 */
  prune: (liveCwdById: ReadonlyMap<string, string>) => void;
};

function persistReadPatch(
  { unread, dismissedAlerts }: SessionMetaState,
  sessionId: string,
  dismiss?: DismissedSessionAlerts | string | null,
): Partial<SessionMetaState> {
  const patch: Partial<SessionMetaState> = {};
  if (unread[sessionId]) {
    const { [sessionId]: _removed, ...nextUnread } = unread;
    persistUnread(nextUnread);
    patch.unread = nextUnread;
  }
  const current = dismissedAlerts[sessionId];
  const merged = mergeDismissedAlerts(current, dismiss);
  if (merged && merged !== current) {
    const nextDismissed = { ...dismissedAlerts, [sessionId]: merged };
    persistDismissedAlerts(nextDismissed);
    patch.dismissedAlerts = nextDismissed;
  }
  return patch;
}

export const useSessionMeta = create<SessionMetaState>()((set, get) => ({
  orderByCwd: loadOrder(),
  unread: loadUnread(),
  todos: loadTodos(),
  dismissedAlerts: loadDismissedAlerts(),
  workspaceOrder: loadWorkspaceOrder(),
  recentWorkspaces: loadRecentWorkspaces(),

  reorder: (cwd, currentIds, fromId, targetId, edge) => {
    if (!cwd) return;
    const moved = moveSessionIdInGroup(currentIds, get().todos, fromId, targetId, edge);
    if (!moved || moved.length <= 1) return;
    const orderByCwd = { ...get().orderByCwd, [cwd]: moved };
    persistOrder(orderByCwd);
    set({ orderByCwd });
  },

  trackSessions: (sessions) => {
    const { orderByCwd, recentWorkspaces } = get();
    const idsByCwd = new Map<string, string[]>();
    for (const { cwd, id } of sessions) {
      const ids = idsByCwd.get(cwd);
      if (ids) ids.push(id);
      else idsByCwd.set(cwd, [id]);
    }
    let nextOrder: OrderByCwd | undefined;
    for (const [cwd, ids] of idsByCwd) {
      const previous = orderByCwd[cwd] ?? [];
      const known = new Set(previous);
      const added = ids.filter((id) => !known.has(id));
      if (added.length === 0) continue;
      nextOrder ??= { ...orderByCwd };
      nextOrder[cwd] = [...added, ...previous];
    }
    const knownWorkspaces = new Set(recentWorkspaces);
    const newWorkspaces = [...idsByCwd.keys()].filter((cwd) => !knownWorkspaces.has(cwd));
    if (nextOrder) persistOrder(nextOrder);
    const nextWorkspaces =
      newWorkspaces.length > 0 ? [...recentWorkspaces, ...newWorkspaces] : null;
    if (nextWorkspaces) persistRecentWorkspaces(nextWorkspaces);
    if (nextOrder || nextWorkspaces) {
      set({
        orderByCwd: nextOrder ?? orderByCwd,
        recentWorkspaces: nextWorkspaces ?? recentWorkspaces,
      });
    }
  },

  trackEmptyWorkspaces: (cwds) => {
    const { recentWorkspaces } = get();
    const known = new Set(recentWorkspaces);
    const added = cwds.filter((cwd) => !known.has(cwd));
    if (added.length === 0) return;
    const order = [...recentWorkspaces, ...added];
    persistRecentWorkspaces(order);
    set({ recentWorkspaces: order });
  },

  bumpSession: (cwd, sessionId) => {
    const { orderByCwd } = get();
    const ids = orderByCwd[cwd] ?? [];
    if (ids[0] === sessionId) return;
    const next = { ...orderByCwd, [cwd]: moveToFront(ids, sessionId) };
    persistOrder(next);
    set({ orderByCwd: next });
  },

  reorderWorkspaces: (currentCwds, fromCwd, targetCwd, edge) => {
    // 记录当前完整顺序，已移除的工作区随下次拖动自然淘汰。
    const moved = moveSessionId(currentCwds, fromCwd, targetCwd, edge);
    if (!moved || moved.length <= 1) return;
    persistWorkspaceOrder(moved);
    set({ workspaceOrder: moved });
  },

  resetWorkspaceOrder: () => {
    if (get().workspaceOrder.length === 0) return;
    persistWorkspaceOrder([]);
    set({ workspaceOrder: [] });
  },

  markUnread: (sessionId) => {
    if (!sessionId || sessionId === "draft-session") return;
    const current = get().unread;
    if (current[sessionId]) return;
    const unread: UnreadMap = { ...current, [sessionId]: true };
    persistUnread(unread);
    set({ unread });
  },

  markRead: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const patch = persistReadPatch(get(), sessionId, dismiss);
    if (patch.unread || patch.dismissedAlerts) set(patch);
  },

  markTodo: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const state = get();
    const patch = persistReadPatch(state, sessionId, dismiss);
    const { todos } = state;
    if (!todos[sessionId]) {
      const nextTodos: TodoMap = { ...todos, [sessionId]: true };
      persistTodos(nextTodos);
      patch.todos = nextTodos;
    }
    if (patch.todos || patch.unread || patch.dismissedAlerts) set(patch);
  },

  markDone: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const state = get();
    const patch = persistReadPatch(state, sessionId, dismiss);
    const { todos } = state;
    if (todos[sessionId]) {
      const { [sessionId]: _removed, ...nextTodos } = todos;
      persistTodos(nextTodos);
      patch.todos = nextTodos;
    }
    if (patch.todos || patch.unread || patch.dismissedAlerts) set(patch);
  },

  clearDismissedAlerts: (sessionId, mask) => {
    if (!sessionId) return;
    const current = get().dismissedAlerts;
    const existing = current[sessionId];
    if (!existing) return;
    const clearOutcome = mask ? Boolean(mask.outcome) : true;
    const clearSwarm = mask ? Boolean(mask.swarm) : true;
    const clearPlan = mask ? Boolean(mask.plan) : true;
    let changed = false;
    const nextEntry: DismissedSessionAlerts = { ...existing };
    if (
      clearOutcome &&
      (nextEntry.outcome || nextEntry.outcomeKind || nextEntry.outcomeAtMs !== undefined)
    ) {
      delete nextEntry.outcome;
      delete nextEntry.outcomeKind;
      delete nextEntry.outcomeAtMs;
      changed = true;
    }
    if (clearSwarm && nextEntry.swarm) {
      delete nextEntry.swarm;
      changed = true;
    }
    if (clearPlan && nextEntry.plan) {
      delete nextEntry.plan;
      changed = true;
    }
    if (!changed) return;
    let next: DismissedAlertMap;
    if (!nextEntry.outcome && !nextEntry.swarm && !nextEntry.plan) {
      const { [sessionId]: _removed, ...rest } = current;
      next = rest;
    } else {
      next = { ...current, [sessionId]: nextEntry };
    }
    persistDismissedAlerts(next);
    set({ dismissedAlerts: next });
  },

  removeSession: (sessionId) => {
    if (!sessionId) return;
    const { orderByCwd, unread, todos, dismissedAlerts } = get();
    let orderChanged = false;
    const nextOrder: OrderByCwd = {};
    for (const [cwd, ids] of Object.entries(orderByCwd)) {
      if (!ids.includes(sessionId)) {
        nextOrder[cwd] = ids;
        continue;
      }
      orderChanged = true;
      const filtered = ids.filter((id) => id !== sessionId);
      if (filtered.length > 0) nextOrder[cwd] = filtered;
    }

    const unreadChanged = Boolean(unread[sessionId]);
    let nextUnread = unread;
    if (unreadChanged) {
      const { [sessionId]: _removed, ...rest } = unread;
      nextUnread = rest;
    }

    const todoChanged = Boolean(todos[sessionId]);
    let nextTodos = todos;
    if (todoChanged) {
      const { [sessionId]: _removed, ...rest } = todos;
      nextTodos = rest;
    }

    const dismissedChanged = sessionId in dismissedAlerts;
    let nextDismissed = dismissedAlerts;
    if (dismissedChanged) {
      const { [sessionId]: _removed, ...rest } = dismissedAlerts;
      nextDismissed = rest;
    }

    if (!orderChanged && !unreadChanged && !todoChanged && !dismissedChanged) return;
    if (orderChanged) persistOrder(nextOrder);
    if (unreadChanged) persistUnread(nextUnread);
    if (todoChanged) persistTodos(nextTodos);
    if (dismissedChanged) persistDismissedAlerts(nextDismissed);
    set({
      ...(orderChanged ? { orderByCwd: nextOrder } : {}),
      ...(unreadChanged ? { unread: nextUnread } : {}),
      ...(todoChanged ? { todos: nextTodos } : {}),
      ...(dismissedChanged ? { dismissedAlerts: nextDismissed } : {}),
    });
  },

  prune: (liveCwdById) => {
    const { orderByCwd, unread, todos, dismissedAlerts } = get();

    let orderChanged = false;
    const nextOrder: OrderByCwd = {};
    for (const [cwd, ids] of Object.entries(orderByCwd)) {
      const filtered = ids.filter((id) => liveCwdById.get(id) === cwd);
      if (filtered.length === 0) {
        orderChanged = true;
        continue;
      }
      if (!sameList(ids, filtered)) orderChanged = true;
      nextOrder[cwd] = filtered;
    }

    let unreadChanged = false;
    const nextUnread: UnreadMap = {};
    for (const id of Object.keys(unread)) {
      if (liveCwdById.has(id)) nextUnread[id] = true;
      else unreadChanged = true;
    }

    let todoChanged = false;
    const nextTodos: TodoMap = {};
    for (const id of Object.keys(todos)) {
      if (liveCwdById.has(id)) nextTodos[id] = true;
      else todoChanged = true;
    }

    let dismissedChanged = false;
    const nextDismissed: DismissedAlertMap = {};
    for (const [id, entry] of Object.entries(dismissedAlerts)) {
      if (liveCwdById.has(id)) nextDismissed[id] = entry;
      else dismissedChanged = true;
    }

    if (!orderChanged && !unreadChanged && !todoChanged && !dismissedChanged) return;
    if (orderChanged) persistOrder(nextOrder);
    if (unreadChanged) persistUnread(nextUnread);
    if (todoChanged) persistTodos(nextTodos);
    if (dismissedChanged) persistDismissedAlerts(nextDismissed);
    set({
      ...(orderChanged ? { orderByCwd: nextOrder } : {}),
      ...(unreadChanged ? { unread: nextUnread } : {}),
      ...(todoChanged ? { todos: nextTodos } : {}),
      ...(dismissedChanged ? { dismissedAlerts: nextDismissed } : {}),
    });
  },
}));

// 同浏览器多标签页同步：跟进其他标签中的排序、已读与手动 Todo/Done 标记。
if (typeof window !== "undefined") {
  window.addEventListener("storage", (event) => {
    if (event.key === SESSION_ORDER_KEY) {
      useSessionMeta.setState({ orderByCwd: loadOrder() });
    } else if (event.key === SESSION_UNREAD_KEY) {
      useSessionMeta.setState({ unread: loadUnread() });
    } else if (event.key === SESSION_TODO_KEY) {
      useSessionMeta.setState({ todos: loadTodos() });
    } else if (event.key === SESSION_DISMISSED_OUTCOME_KEY) {
      useSessionMeta.setState({ dismissedAlerts: loadDismissedAlerts() });
    } else if (event.key === WORKSPACE_ORDER_KEY) {
      useSessionMeta.setState({ workspaceOrder: loadWorkspaceOrder() });
    } else if (event.key === RECENT_WORKSPACES_KEY) {
      useSessionMeta.setState({ recentWorkspaces: loadRecentWorkspaces() });
    }
  });
}
