// 会话侧栏工作流元数据：会话/工作区排序、未读标记、手动 Todo 与一次性提醒已读消隐。
// 持久化在 Core 侧 `~/.moc/web-session-meta.json`，经 `web/session_meta` 与
// `web/session_meta_patch` 增量合并读写，跨端口、跨浏览器与重启稳定保留；
// 旧版 localStorage 键仅在 Core 文件尚未创建时做一次无损迁移，随后清理。

import { create } from "zustand";
import { clientListeners, rpc } from "@/protocol/client";
import type {
  SessionInfo,
  WebDismissedAlertClearMask,
  WebDismissedAlerts,
  WebSessionMeta,
  WebSessionMetaDocument,
  WebSessionMetaPatchParams,
} from "@/protocol/types";

/** 会话归属的工作区分组键：受管工作树归并到所属主仓库，普通会话按 cwd 分组。 */
export function workspaceKey(session: Pick<SessionInfo, "cwd" | "worktree">): string {
  return session.worktree?.repo_root || session.cwd;
}

/** 旧版 localStorage 键：Core 尚未生成 `web-session-meta.json` 时一次性迁入，之后作废。 */
export const SESSION_ORDER_KEY = "moc-web-session-order";
export const SESSION_UNREAD_KEY = "moc-web-session-unread";
export const SESSION_TODO_KEY = "moc-web-session-todo";
export const SESSION_DISMISSED_OUTCOME_KEY = "moc-web-session-dismissed-outcome";
export const WORKSPACE_ORDER_KEY = "moc-web-workspace-order";
export const RECENT_WORKSPACES_KEY = "moc-web-recent-workspaces";

const LEGACY_KEYS = [
  SESSION_ORDER_KEY,
  SESSION_UNREAD_KEY,
  SESSION_TODO_KEY,
  SESSION_DISMISSED_OUTCOME_KEY,
  WORKSPACE_ORDER_KEY,
  RECENT_WORKSPACES_KEY,
] as const;

/** 短防抖合批窗口：将同一操作周期内的多条改动（如 prune + track + clear）合并为单次 RPC。 */
const PATCH_DEBOUNCE_MS = 50;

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

type SessionMetaData = {
  orderByCwd: OrderByCwd;
  unread: UnreadMap;
  todos: TodoMap;
  dismissedAlerts: DismissedAlertMap;
  workspaceOrder: string[];
  recentWorkspaces: string[];
};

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
    } else if (typeof record.outcome_kind === "string" && record.outcome_kind) {
      out.outcomeKind = record.outcome_kind;
    }
    const atMs =
      typeof record.outcomeAtMs === "number"
        ? record.outcomeAtMs
        : typeof record.outcome_at_ms === "number"
          ? record.outcome_at_ms
          : undefined;
    if (atMs !== undefined && Number.isFinite(atMs) && atMs >= 0) {
      out.outcomeAtMs = atMs;
    }
  }
  if (typeof record.swarm === "string" && record.swarm) {
    out.swarm = normalizeSwarmAlertKey(record.swarm);
  }
  if (typeof record.plan === "string" && record.plan) out.plan = record.plan;
  return out.outcome || out.swarm || out.plan ? out : null;
}

function toWireDismissed(entry: DismissedSessionAlerts): WebDismissedAlerts {
  const out: WebDismissedAlerts = {};
  if (entry.outcome) {
    out.outcome = entry.outcome;
    if (entry.outcomeKind) out.outcome_kind = entry.outcomeKind;
    if (entry.outcomeAtMs !== undefined) out.outcome_at_ms = entry.outcomeAtMs;
  }
  if (entry.swarm) out.swarm = normalizeSwarmAlertKey(entry.swarm);
  if (entry.plan) out.plan = entry.plan;
  return out;
}

function fromWireMeta(wire: WebSessionMeta): SessionMetaData {
  const orderByCwd: OrderByCwd = {};
  for (const [cwd, ids] of Object.entries(wire.order_by_cwd ?? {})) {
    if (!cwd) continue;
    const clean = sanitizeIds(ids);
    if (clean.length > 0) orderByCwd[cwd] = clean;
  }
  const unread: UnreadMap = {};
  for (const id of sanitizeIds(wire.unread)) unread[id] = true;
  const todos: TodoMap = {};
  for (const id of sanitizeIds(wire.todos)) todos[id] = true;
  const dismissedAlerts: DismissedAlertMap = {};
  for (const [id, entry] of Object.entries(wire.dismissed_alerts ?? {})) {
    if (!id || id === "draft-session") continue;
    const normalized = normalizeDismissedAlerts(entry);
    if (normalized) dismissedAlerts[id] = normalized;
  }
  const workspaceOrder = sanitizeIds(wire.workspace_order);
  return {
    orderByCwd,
    unread,
    todos,
    dismissedAlerts,
    workspaceOrder: workspaceOrder.length > 1 ? workspaceOrder : [],
    recentWorkspaces: sanitizeIds(wire.recent_workspaces),
  };
}

function loadLegacyOrder(): OrderByCwd {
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

function loadLegacyWorkspaceOrder(): string[] {
  try {
    const raw = localStorage.getItem(WORKSPACE_ORDER_KEY);
    const cwds = sanitizeIds(raw ? JSON.parse(raw) : null);
    return cwds.length > 1 ? cwds : [];
  } catch {
    return [];
  }
}

function loadLegacyRecentWorkspaces(): string[] {
  try {
    return sanitizeIds(JSON.parse(localStorage.getItem(RECENT_WORKSPACES_KEY) ?? "null"));
  } catch {
    return [];
  }
}

function loadLegacyIdMap(key: string): Record<string, true> {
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

function loadLegacyDismissedAlerts(): DismissedAlertMap {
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

function readLegacyData(): SessionMetaData {
  return {
    orderByCwd: loadLegacyOrder(),
    unread: loadLegacyIdMap(SESSION_UNREAD_KEY),
    todos: loadLegacyIdMap(SESSION_TODO_KEY),
    dismissedAlerts: loadLegacyDismissedAlerts(),
    workspaceOrder: loadLegacyWorkspaceOrder(),
    recentWorkspaces: loadLegacyRecentWorkspaces(),
  };
}

function hasAnyLegacyData(data: SessionMetaData): boolean {
  return (
    Object.keys(data.orderByCwd).length > 0 ||
    Object.keys(data.unread).length > 0 ||
    Object.keys(data.todos).length > 0 ||
    Object.keys(data.dismissedAlerts).length > 0 ||
    data.workspaceOrder.length > 0 ||
    data.recentWorkspaces.length > 0
  );
}

function clearLegacyStorage(): void {
  try {
    for (const key of LEGACY_KEYS) localStorage.removeItem(key);
  } catch {
    // 隐私模式或存储受限时忽略清理失败
  }
}

function legacyDataToPatch(data: SessionMetaData): WebSessionMetaPatchParams {
  const patch: WebSessionMetaPatchParams = {};
  if (Object.keys(data.orderByCwd).length > 0) {
    patch.set_order_by_cwd = { ...data.orderByCwd };
  }
  if (data.recentWorkspaces.length > 0) {
    patch.add_recent_workspaces = [...data.recentWorkspaces];
  }
  if (data.workspaceOrder.length > 1) {
    patch.set_workspace_order = [...data.workspaceOrder];
  }
  if (Object.keys(data.unread).length > 0) {
    patch.set_unread = Object.fromEntries(Object.keys(data.unread).map((id) => [id, true]));
  }
  if (Object.keys(data.todos).length > 0) {
    patch.set_todos = Object.fromEntries(Object.keys(data.todos).map((id) => [id, true]));
  }
  if (Object.keys(data.dismissedAlerts).length > 0) {
    patch.merge_dismissed_alerts = Object.fromEntries(
      Object.entries(data.dismissedAlerts).map(([id, entry]) => [id, toWireDismissed(entry)]),
    );
  }
  return patch;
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

function isPatchEmpty(patch: WebSessionMetaPatchParams | null | undefined): boolean {
  if (!patch) return true;
  return (
    (!patch.set_order_by_cwd || Object.keys(patch.set_order_by_cwd).length === 0) &&
    (!patch.add_recent_workspaces || patch.add_recent_workspaces.length === 0) &&
    patch.set_workspace_order === undefined &&
    (!patch.set_unread || Object.keys(patch.set_unread).length === 0) &&
    (!patch.set_todos || Object.keys(patch.set_todos).length === 0) &&
    (!patch.merge_dismissed_alerts || Object.keys(patch.merge_dismissed_alerts).length === 0) &&
    (!patch.clear_dismissed_alerts || Object.keys(patch.clear_dismissed_alerts).length === 0) &&
    (!patch.remove_sessions || patch.remove_sessions.length === 0) &&
    patch.prune_live_cwd_by_id === undefined
  );
}

function pruneEmptyRecord<T>(record: Record<string, T> | undefined): Record<string, T> | undefined {
  return record && Object.keys(record).length > 0 ? record : undefined;
}

function dropSessionFromPatch(patch: WebSessionMetaPatchParams, id: string): void {
  if (patch.set_unread) {
    delete patch.set_unread[id];
    patch.set_unread = pruneEmptyRecord(patch.set_unread);
  }
  if (patch.set_todos) {
    delete patch.set_todos[id];
    patch.set_todos = pruneEmptyRecord(patch.set_todos);
  }
  if (patch.merge_dismissed_alerts) {
    delete patch.merge_dismissed_alerts[id];
    patch.merge_dismissed_alerts = pruneEmptyRecord(patch.merge_dismissed_alerts);
  }
  if (patch.clear_dismissed_alerts) {
    delete patch.clear_dismissed_alerts[id];
    patch.clear_dismissed_alerts = pruneEmptyRecord(patch.clear_dismissed_alerts);
  }
  if (patch.set_order_by_cwd) {
    for (const [cwd, ids] of Object.entries(patch.set_order_by_cwd)) {
      if (ids.includes(id)) {
        patch.set_order_by_cwd[cwd] = ids.filter((item) => item !== id);
      }
    }
  }
}

function unremoveSession(patch: WebSessionMetaPatchParams, id: string): void {
  if (!patch.remove_sessions?.includes(id)) return;
  const filtered = patch.remove_sessions.filter((item) => item !== id);
  patch.remove_sessions = filtered.length > 0 ? filtered : undefined;
}

/** 将后到的补丁 `delta` 按时间序合并到 `base` 中，保证与 Core `apply_patch` 顺序严格一致。 */
function combinePatches(
  base: WebSessionMetaPatchParams | null,
  delta: WebSessionMetaPatchParams | null,
): WebSessionMetaPatchParams | null {
  if (isPatchEmpty(delta)) return base;
  if (isPatchEmpty(base)) return delta ? { ...delta } : null;
  const next: WebSessionMetaPatchParams = {
    ...(base?.set_order_by_cwd ? { set_order_by_cwd: { ...base.set_order_by_cwd } } : {}),
    ...(base?.add_recent_workspaces
      ? { add_recent_workspaces: [...base.add_recent_workspaces] }
      : {}),
    ...(base?.set_workspace_order != null
      ? { set_workspace_order: [...base.set_workspace_order] }
      : {}),
    ...(base?.set_unread ? { set_unread: { ...base.set_unread } } : {}),
    ...(base?.set_todos ? { set_todos: { ...base.set_todos } } : {}),
    ...(base?.merge_dismissed_alerts
      ? {
          merge_dismissed_alerts: Object.fromEntries(
            Object.entries(base.merge_dismissed_alerts).map(([id, entry]) => [id, { ...entry }]),
          ),
        }
      : {}),
    ...(base?.clear_dismissed_alerts
      ? {
          clear_dismissed_alerts: Object.fromEntries(
            Object.entries(base.clear_dismissed_alerts).map(([id, mask]) => [id, { ...mask }]),
          ),
        }
      : {}),
    ...(base?.remove_sessions ? { remove_sessions: [...base.remove_sessions] } : {}),
    ...(base?.prune_live_cwd_by_id
      ? { prune_live_cwd_by_id: { ...base.prune_live_cwd_by_id } }
      : {}),
    ...(base?.prune_keep_workspaces
      ? { prune_keep_workspaces: [...base.prune_keep_workspaces] }
      : {}),
  };

  if (delta?.set_order_by_cwd) {
    next.set_order_by_cwd ??= {};
    for (const [cwd, ids] of Object.entries(delta.set_order_by_cwd)) {
      next.set_order_by_cwd[cwd] = [...ids];
      for (const id of ids) unremoveSession(next, id);
    }
  }

  if (delta?.add_recent_workspaces?.length) {
    const merged = new Set(next.add_recent_workspaces ?? []);
    for (const cwd of delta.add_recent_workspaces) merged.add(cwd);
    next.add_recent_workspaces = [...merged];
    if (next.prune_keep_workspaces) {
      const keep = new Set(next.prune_keep_workspaces);
      for (const cwd of delta.add_recent_workspaces) keep.add(cwd);
      next.prune_keep_workspaces = [...keep];
    }
  }

  if (delta?.set_workspace_order != null) {
    next.set_workspace_order = [...delta.set_workspace_order];
  }

  if (delta?.set_unread) {
    next.set_unread ??= {};
    for (const [id, flag] of Object.entries(delta.set_unread)) {
      next.set_unread[id] = flag;
      if (flag) unremoveSession(next, id);
    }
  }

  if (delta?.set_todos) {
    next.set_todos ??= {};
    for (const [id, flag] of Object.entries(delta.set_todos)) {
      next.set_todos[id] = flag;
      if (flag) unremoveSession(next, id);
    }
  }

  if (delta?.merge_dismissed_alerts) {
    next.merge_dismissed_alerts ??= {};
    for (const [id, incoming] of Object.entries(delta.merge_dismissed_alerts)) {
      unremoveSession(next, id);
      const current = next.merge_dismissed_alerts[id];
      const merged: WebDismissedAlerts = current ? { ...current } : {};
      if (incoming.outcome) {
        merged.outcome = incoming.outcome;
        if (incoming.outcome_kind) merged.outcome_kind = incoming.outcome_kind;
        else delete merged.outcome_kind;
        if (incoming.outcome_at_ms !== undefined) merged.outcome_at_ms = incoming.outcome_at_ms;
        else delete merged.outcome_at_ms;
      }
      if (incoming.swarm) merged.swarm = normalizeSwarmAlertKey(incoming.swarm);
      if (incoming.plan) merged.plan = incoming.plan;
      next.merge_dismissed_alerts[id] = merged;

      // 后到的 merge 覆盖同维度先前排队的 clear。
      const clearMask = next.clear_dismissed_alerts?.[id];
      if (clearMask) {
        if (incoming.outcome) clearMask.outcome = false;
        if (incoming.swarm) clearMask.swarm = false;
        if (incoming.plan) clearMask.plan = false;
        if (!clearMask.outcome && !clearMask.swarm && !clearMask.plan) {
          delete next.clear_dismissed_alerts?.[id];
          next.clear_dismissed_alerts = pruneEmptyRecord(next.clear_dismissed_alerts);
        }
      }
    }
  }

  if (delta?.clear_dismissed_alerts) {
    next.clear_dismissed_alerts ??= {};
    for (const [id, mask] of Object.entries(delta.clear_dismissed_alerts)) {
      const existingMask: WebDismissedAlertClearMask = next.clear_dismissed_alerts[id]
        ? { ...next.clear_dismissed_alerts[id] }
        : {};
      if (mask.outcome) existingMask.outcome = true;
      if (mask.swarm) existingMask.swarm = true;
      if (mask.plan) existingMask.plan = true;
      if (existingMask.outcome || existingMask.swarm || existingMask.plan) {
        next.clear_dismissed_alerts[id] = existingMask;
      }
      // 后到的 clear 撤销同维度先前排队的 merge。
      const pendingMerge = next.merge_dismissed_alerts?.[id];
      if (pendingMerge) {
        if (mask.outcome) {
          delete pendingMerge.outcome;
          delete pendingMerge.outcome_kind;
          delete pendingMerge.outcome_at_ms;
        }
        if (mask.swarm) delete pendingMerge.swarm;
        if (mask.plan) delete pendingMerge.plan;
        if (!pendingMerge.outcome && !pendingMerge.swarm && !pendingMerge.plan) {
          delete next.merge_dismissed_alerts?.[id];
          next.merge_dismissed_alerts = pruneEmptyRecord(next.merge_dismissed_alerts);
        }
      }
    }
  }

  if (delta?.remove_sessions?.length) {
    const removed = new Set(next.remove_sessions ?? []);
    for (const id of delta.remove_sessions) {
      dropSessionFromPatch(next, id);
      removed.add(id);
    }
    next.remove_sessions = [...removed];
  }

  if (delta?.prune_live_cwd_by_id != null) {
    next.prune_live_cwd_by_id = { ...delta.prune_live_cwd_by_id };
    if (delta.prune_keep_workspaces != null) {
      next.prune_keep_workspaces = [...delta.prune_keep_workspaces];
    } else {
      delete next.prune_keep_workspaces;
    }
  }

  return isPatchEmpty(next) ? null : next;
}

/** 在本地副本上重放未落盘的乐观补丁，避免服务端回包或他端广播闪回旧视图。 */
function applyPatchLocal(base: SessionMetaData, patch: WebSessionMetaPatchParams): SessionMetaData {
  const orderByCwd: OrderByCwd = { ...base.orderByCwd };
  const unread: UnreadMap = { ...base.unread };
  const todos: TodoMap = { ...base.todos };
  const dismissedAlerts: DismissedAlertMap = { ...base.dismissedAlerts };
  let workspaceOrder = [...base.workspaceOrder];
  let recentWorkspaces = [...base.recentWorkspaces];

  if (patch.set_order_by_cwd) {
    for (const [cwd, ids] of Object.entries(patch.set_order_by_cwd)) {
      const clean = sanitizeIds(ids);
      if (clean.length === 0) delete orderByCwd[cwd];
      else orderByCwd[cwd] = clean;
    }
  }

  if (patch.add_recent_workspaces?.length) {
    const known = new Set(recentWorkspaces);
    for (const cwd of patch.add_recent_workspaces) {
      if (cwd && !known.has(cwd)) {
        known.add(cwd);
        recentWorkspaces.push(cwd);
      }
    }
  }

  if (patch.set_workspace_order !== undefined) {
    const clean = sanitizeIds(patch.set_workspace_order);
    workspaceOrder = clean.length > 1 ? clean : [];
  }

  if (patch.set_unread) {
    for (const [id, flag] of Object.entries(patch.set_unread)) {
      if (flag) unread[id] = true;
      else delete unread[id];
    }
  }

  if (patch.set_todos) {
    for (const [id, flag] of Object.entries(patch.set_todos)) {
      if (flag) todos[id] = true;
      else delete todos[id];
    }
  }

  if (patch.merge_dismissed_alerts) {
    for (const [id, incoming] of Object.entries(patch.merge_dismissed_alerts)) {
      const merged = mergeDismissedAlerts(dismissedAlerts[id], normalizeDismissedAlerts(incoming));
      if (merged) dismissedAlerts[id] = merged;
    }
  }

  if (patch.clear_dismissed_alerts) {
    for (const [id, mask] of Object.entries(patch.clear_dismissed_alerts)) {
      const existing = dismissedAlerts[id];
      if (!existing) continue;
      const nextEntry: DismissedSessionAlerts = { ...existing };
      if (mask.outcome) {
        delete nextEntry.outcome;
        delete nextEntry.outcomeKind;
        delete nextEntry.outcomeAtMs;
      }
      if (mask.swarm) delete nextEntry.swarm;
      if (mask.plan) delete nextEntry.plan;
      if (!nextEntry.outcome && !nextEntry.swarm && !nextEntry.plan) delete dismissedAlerts[id];
      else dismissedAlerts[id] = nextEntry;
    }
  }

  if (patch.remove_sessions?.length) {
    for (const id of patch.remove_sessions) {
      for (const [cwd, ids] of Object.entries(orderByCwd)) {
        if (!ids.includes(id)) continue;
        const filtered = ids.filter((item) => item !== id);
        if (filtered.length === 0) delete orderByCwd[cwd];
        else orderByCwd[cwd] = filtered;
      }
      delete unread[id];
      delete todos[id];
      delete dismissedAlerts[id];
    }
  }

  if (patch.prune_live_cwd_by_id) {
    const live = patch.prune_live_cwd_by_id;
    for (const [cwd, ids] of Object.entries(orderByCwd)) {
      const filtered = ids.filter((id) => live[id] === cwd);
      if (filtered.length === 0) delete orderByCwd[cwd];
      else orderByCwd[cwd] = filtered;
    }
    for (const id of Object.keys(unread)) {
      if (!(id in live)) delete unread[id];
    }
    for (const id of Object.keys(todos)) {
      if (!(id in live)) delete todos[id];
    }
    for (const id of Object.keys(dismissedAlerts)) {
      if (!(id in live)) delete dismissedAlerts[id];
    }
    if (patch.prune_keep_workspaces) {
      const keep = new Set<string>([...Object.values(live), ...patch.prune_keep_workspaces]);
      recentWorkspaces = recentWorkspaces.filter((cwd) => keep.has(cwd));
      const nextWsOrder = workspaceOrder.filter((cwd) => keep.has(cwd));
      workspaceOrder = nextWsOrder.length > 1 ? nextWsOrder : [];
    }
  }

  return { orderByCwd, unread, todos, dismissedAlerts, workspaceOrder, recentWorkspaces };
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

// ---------- Core 持久化同步队列 ----------

let hydrated = false;
let lastRevision: string | null = null;
let inFlightLoad: Promise<void> | null = null;
let pendingPatch: WebSessionMetaPatchParams | null = null;
let flushTimer: ReturnType<typeof setTimeout> | null = null;
let writeChain: Promise<void> = Promise.resolve();
const inFlightPatches: WebSessionMetaPatchParams[] = [];

/** 同浏览器标签页互通；BroadcastChannel 不可用时只靠服务端广播。 */
const channel =
  typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("moc-web-session-meta");

function adoptDocument(doc: WebSessionMetaDocument): void {
  if (!doc || typeof doc !== "object" || !doc.state) return;
  if (doc.revision === lastRevision && inFlightPatches.length === 0 && isPatchEmpty(pendingPatch)) {
    return;
  }
  lastRevision = doc.revision;
  let next = fromWireMeta(doc.state);
  for (const patch of inFlightPatches) {
    next = applyPatchLocal(next, patch);
  }
  if (pendingPatch) {
    next = applyPatchLocal(next, pendingPatch);
  }
  useSessionMeta.setState(next);
}

function scheduleFlush(delayMs = PATCH_DEBOUNCE_MS): void {
  if (!hydrated || isPatchEmpty(pendingPatch)) return;
  if (flushTimer !== null) {
    if (delayMs === 0) {
      clearTimeout(flushTimer);
      flushTimer = null;
    } else {
      return;
    }
  }
  flushTimer = setTimeout(() => {
    flushTimer = null;
    void flushSessionMetaSync();
  }, delayMs);
}

function enqueuePatch(delta: WebSessionMetaPatchParams): void {
  pendingPatch = combinePatches(pendingPatch, delta);
  if (hydrated) scheduleFlush();
}

/** 立即冲刷已排队的增量补丁到 Core（页面离开前或单测可显式调用）。 */
export function flushSessionMetaSync(): Promise<void> {
  if (flushTimer !== null) {
    clearTimeout(flushTimer);
    flushTimer = null;
  }
  if (!hydrated || isPatchEmpty(pendingPatch)) return writeChain;
  const batch = pendingPatch;
  pendingPatch = null;
  if (!batch) return writeChain;

  inFlightPatches.push(batch);
  writeChain = writeChain.then(async () => {
    try {
      const doc = await rpc.call<WebSessionMetaDocument>("web/session_meta_patch", batch);
      const idx = inFlightPatches.indexOf(batch);
      if (idx >= 0) inFlightPatches.splice(idx, 1);
      if (doc && typeof doc === "object" && doc.state) {
        adoptDocument(doc);
        channel?.postMessage(doc);
      }
    } catch {
      const idx = inFlightPatches.indexOf(batch);
      if (idx >= 0) inFlightPatches.splice(idx, 1);
      // 断线或临时错误：把未确认补丁放回队首，重连后自动补写。
      pendingPatch = combinePatches(batch, pendingPatch);
    }
    if (hydrated && !isPatchEmpty(pendingPatch)) {
      scheduleFlush(0);
    }
  });
  return writeChain;
}

async function readFromCore(): Promise<void> {
  try {
    let doc = await rpc.call<WebSessionMetaDocument>("web/session_meta", {});
    if (!doc || typeof doc !== "object" || !doc.state) return;
    if (doc.exists) {
      clearLegacyStorage();
    } else {
      const legacy = readLegacyData();
      if (hasAnyLegacyData(legacy)) {
        try {
          const migrated = await rpc.call<WebSessionMetaDocument>(
            "web/session_meta_patch",
            legacyDataToPatch(legacy),
          );
          if (migrated && typeof migrated === "object" && migrated.state) {
            doc = migrated;
            clearLegacyStorage();
            channel?.postMessage(doc);
          }
        } catch {
          // 迁移失败时保留旧 localStorage，下次连接再试。
        }
      } else {
        clearLegacyStorage();
      }
    }
    hydrated = true;
    adoptDocument(doc);
    if (!isPatchEmpty(pendingPatch)) {
      scheduleFlush(0);
    }
  } catch {
    // 离线或旧服务端暂不支持时保持内存态，不阻断页面加载。
  }
}

/** 若首次连接正在拉取 Core 的 `web/session_meta`，等待其就绪后再裁剪与消隐侧栏状态。 */
export function waitForSessionMeta(): Promise<void> {
  return inFlightLoad ?? Promise.resolve();
}

/** 仅用于测试重置内部同步状态。 */
export function resetSessionMetaSyncForTest(): void {
  if (flushTimer !== null) {
    clearTimeout(flushTimer);
    flushTimer = null;
  }
  hydrated = false;
  lastRevision = null;
  inFlightLoad = null;
  pendingPatch = null;
  inFlightPatches.length = 0;
  writeChain = Promise.resolve();
}

export type SessionMetaState = SessionMetaData & {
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
  prune: (liveCwdById: ReadonlyMap<string, string>, keepWorkspaces?: readonly string[]) => void;
};

function buildReadUpdate(
  { unread, dismissedAlerts }: SessionMetaState,
  sessionId: string,
  dismiss?: DismissedSessionAlerts | string | null,
): { patch: Partial<SessionMetaData>; wire: WebSessionMetaPatchParams } {
  const patch: Partial<SessionMetaData> = {};
  const wire: WebSessionMetaPatchParams = {};
  if (unread[sessionId]) {
    const { [sessionId]: _removed, ...nextUnread } = unread;
    patch.unread = nextUnread;
    wire.set_unread = { [sessionId]: false };
  }
  const current = dismissedAlerts[sessionId];
  const merged = mergeDismissedAlerts(current, dismiss);
  if (merged && merged !== current) {
    patch.dismissedAlerts = { ...dismissedAlerts, [sessionId]: merged };
    const normalizedIncoming = normalizeDismissedAlerts(dismiss);
    if (normalizedIncoming) {
      wire.merge_dismissed_alerts = { [sessionId]: toWireDismissed(normalizedIncoming) };
    }
  }
  return { patch, wire };
}

export const useSessionMeta = create<SessionMetaState>()((set, get) => ({
  ...readLegacyData(),

  reorder: (cwd, currentIds, fromId, targetId, edge) => {
    if (!cwd) return;
    const moved = moveSessionIdInGroup(currentIds, get().todos, fromId, targetId, edge);
    if (!moved || moved.length <= 1) return;
    const orderByCwd = { ...get().orderByCwd, [cwd]: moved };
    set({ orderByCwd });
    enqueuePatch({ set_order_by_cwd: { [cwd]: moved } });
  },

  trackSessions: (sessions) => {
    const { orderByCwd, recentWorkspaces } = get();
    const idsByCwd = new Map<string, string[]>();
    for (const session of sessions) {
      const key = workspaceKey(session);
      const ids = idsByCwd.get(key);
      if (ids) ids.push(session.id);
      else idsByCwd.set(key, [session.id]);
    }
    let nextOrder: OrderByCwd | undefined;
    const changedOrders: Record<string, string[]> = {};
    for (const [cwd, ids] of idsByCwd) {
      const previous = orderByCwd[cwd] ?? [];
      const known = new Set(previous);
      const added = ids.filter((id) => !known.has(id));
      if (added.length === 0) continue;
      nextOrder ??= { ...orderByCwd };
      const updated = [...added, ...previous];
      nextOrder[cwd] = updated;
      changedOrders[cwd] = updated;
    }
    const knownWorkspaces = new Set(recentWorkspaces);
    const newWorkspaces = [...idsByCwd.keys()].filter((cwd) => !knownWorkspaces.has(cwd));
    const nextWorkspaces =
      newWorkspaces.length > 0 ? [...recentWorkspaces, ...newWorkspaces] : null;
    if (nextOrder || nextWorkspaces) {
      set({
        orderByCwd: nextOrder ?? orderByCwd,
        recentWorkspaces: nextWorkspaces ?? recentWorkspaces,
      });
      enqueuePatch({
        ...(Object.keys(changedOrders).length > 0 ? { set_order_by_cwd: changedOrders } : {}),
        ...(newWorkspaces.length > 0 ? { add_recent_workspaces: newWorkspaces } : {}),
      });
    }
  },

  trackEmptyWorkspaces: (cwds) => {
    const { recentWorkspaces } = get();
    const known = new Set(recentWorkspaces);
    const added = cwds.filter((cwd) => cwd && !known.has(cwd));
    if (added.length === 0) return;
    const order = [...recentWorkspaces, ...added];
    set({ recentWorkspaces: order });
    enqueuePatch({ add_recent_workspaces: added });
  },

  bumpSession: (cwd, sessionId) => {
    if (!cwd || !sessionId || sessionId === "draft-session") return;
    const { orderByCwd } = get();
    const ids = orderByCwd[cwd] ?? [];
    if (ids[0] === sessionId) return;
    const bumped = moveToFront(ids, sessionId);
    set({ orderByCwd: { ...orderByCwd, [cwd]: bumped } });
    enqueuePatch({ set_order_by_cwd: { [cwd]: bumped } });
  },

  reorderWorkspaces: (currentCwds, fromCwd, targetCwd, edge) => {
    // 记录当前完整顺序，已移除的工作区随下次拖动或裁剪淘汰。
    const moved = moveSessionId(currentCwds, fromCwd, targetCwd, edge);
    if (!moved || moved.length <= 1) return;
    set({ workspaceOrder: moved });
    enqueuePatch({ set_workspace_order: moved });
  },

  resetWorkspaceOrder: () => {
    if (get().workspaceOrder.length === 0) return;
    set({ workspaceOrder: [] });
    enqueuePatch({ set_workspace_order: [] });
  },

  markUnread: (sessionId) => {
    if (!sessionId || sessionId === "draft-session") return;
    const current = get().unread;
    if (current[sessionId]) return;
    set({ unread: { ...current, [sessionId]: true } });
    enqueuePatch({ set_unread: { [sessionId]: true } });
  },

  markRead: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const { patch, wire } = buildReadUpdate(get(), sessionId, dismiss);
    if (patch.unread || patch.dismissedAlerts) {
      set(patch);
      enqueuePatch(wire);
    }
  },

  markTodo: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const state = get();
    const { patch, wire } = buildReadUpdate(state, sessionId, dismiss);
    if (!state.todos[sessionId]) {
      patch.todos = { ...state.todos, [sessionId]: true };
      wire.set_todos = { [sessionId]: true };
    }
    if (patch.todos || patch.unread || patch.dismissedAlerts) {
      set(patch);
      enqueuePatch(wire);
    }
  },

  markDone: (sessionId, dismiss) => {
    if (!sessionId || sessionId === "draft-session") return;
    const state = get();
    const { patch, wire } = buildReadUpdate(state, sessionId, dismiss);
    if (state.todos[sessionId]) {
      const { [sessionId]: _removed, ...nextTodos } = state.todos;
      patch.todos = nextTodos;
      wire.set_todos = { [sessionId]: false };
    }
    if (patch.todos || patch.unread || patch.dismissedAlerts) {
      set(patch);
      enqueuePatch(wire);
    }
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
    const wireMask: WebDismissedAlertClearMask = {};
    if (
      clearOutcome &&
      (nextEntry.outcome || nextEntry.outcomeKind || nextEntry.outcomeAtMs !== undefined)
    ) {
      delete nextEntry.outcome;
      delete nextEntry.outcomeKind;
      delete nextEntry.outcomeAtMs;
      wireMask.outcome = true;
      changed = true;
    }
    if (clearSwarm && nextEntry.swarm) {
      delete nextEntry.swarm;
      wireMask.swarm = true;
      changed = true;
    }
    if (clearPlan && nextEntry.plan) {
      delete nextEntry.plan;
      wireMask.plan = true;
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
    set({ dismissedAlerts: next });
    enqueuePatch({ clear_dismissed_alerts: { [sessionId]: wireMask } });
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
    set({
      ...(orderChanged ? { orderByCwd: nextOrder } : {}),
      ...(unreadChanged ? { unread: nextUnread } : {}),
      ...(todoChanged ? { todos: nextTodos } : {}),
      ...(dismissedChanged ? { dismissedAlerts: nextDismissed } : {}),
    });
    enqueuePatch({ remove_sessions: [sessionId] });
  },

  prune: (liveCwdById, keepWorkspaces) => {
    const { orderByCwd, unread, todos, dismissedAlerts, workspaceOrder, recentWorkspaces } = get();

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

    let nextRecentWorkspaces = recentWorkspaces;
    let nextWorkspaceOrder = workspaceOrder;
    let wsChanged = false;
    if (keepWorkspaces !== undefined) {
      const keep = new Set<string>([...liveCwdById.values(), ...keepWorkspaces]);
      const filteredRecent = recentWorkspaces.filter((cwd) => keep.has(cwd));
      const filteredOrder = workspaceOrder.filter((cwd) => keep.has(cwd));
      const normalizedOrder = filteredOrder.length > 1 ? filteredOrder : [];
      if (!sameList(recentWorkspaces, filteredRecent)) {
        nextRecentWorkspaces = filteredRecent;
        wsChanged = true;
      }
      if (!sameList(workspaceOrder, normalizedOrder)) {
        nextWorkspaceOrder = normalizedOrder;
        wsChanged = true;
      }
    }

    if (!orderChanged && !unreadChanged && !todoChanged && !dismissedChanged && !wsChanged) return;
    set({
      ...(orderChanged ? { orderByCwd: nextOrder } : {}),
      ...(unreadChanged ? { unread: nextUnread } : {}),
      ...(todoChanged ? { todos: nextTodos } : {}),
      ...(dismissedChanged ? { dismissedAlerts: nextDismissed } : {}),
      ...(wsChanged
        ? { recentWorkspaces: nextRecentWorkspaces, workspaceOrder: nextWorkspaceOrder }
        : {}),
    });
    enqueuePatch({
      prune_live_cwd_by_id: Object.fromEntries(liveCwdById),
      ...(keepWorkspaces !== undefined ? { prune_keep_workspaces: [...keepWorkspaces] } : {}),
    });
  },
}));

// ---------- 连接生命周期与跨端同步 ----------

clientListeners.status.add((status) => {
  if (status === "offline") {
    hydrated = false;
    if (flushTimer !== null) {
      clearTimeout(flushTimer);
      flushTimer = null;
    }
  }
});

clientListeners.ready.add(() => {
  const task = readFromCore().finally(() => {
    if (inFlightLoad === task) inFlightLoad = null;
  });
  inFlightLoad = task;
});

rpc.on("web/session_meta_updated", (doc) => adoptDocument(doc));

channel?.addEventListener("message", (event: MessageEvent<WebSessionMetaDocument>) => {
  adoptDocument(event.data);
});

if (typeof window !== "undefined") {
  window.addEventListener("pagehide", () => {
    if (hydrated && !isPatchEmpty(pendingPatch)) {
      void flushSessionMetaSync();
    }
  });
}
