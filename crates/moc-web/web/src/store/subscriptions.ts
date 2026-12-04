// 单连接多订阅与游标同步管理器：
// - 维护每会话的 `(subscription_id, epoch, last_seq)` 与有界快照前缓冲；
// - 忽略旧订阅/旧 epoch/重复 seq 事件，发现 seq 缺口、缓冲溢出或 `session/subscription_lagged`
//   仅针对受影响会话触发重新 `session/attach`，不连坐同连接上的其他会话；
// - `detachSession` 只调用 `session/detach`，绝不触发 `session/unload`。

import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type {
  SessionAttachMode,
  SessionAttachResult,
  SessionSubscriptionLaggedParams,
  SessionUpdateParams,
} from "@/protocol/types";

/** 应用快照前的有界事件缓冲上限；溢出后丢弃缓冲并在快照落地后触发重同步。 */
const MAX_BUFFER_EVENTS = 512;

type SubscriptionEntry = {
  sessionId: string;
  mode: SessionAttachMode;
  subscriptionId: string | null;
  epoch: number;
  lastSeq: number;
  syncing: boolean;
  buffer: SessionUpdateParams[];
  overflowed: boolean;
};

export type SubscriptionsState = {
  /** 正在 attach / 重同步 / 离线等待同步的会话集合；为 true 时禁止发起依赖空闲的写动作。 */
  syncing: Record<string, boolean>;
};

export const useSubscriptions = create<SubscriptionsState>()(() => ({
  syncing: {},
}));

const entries = new Map<string, SubscriptionEntry>();
const updateListeners = new Set<(params: SessionUpdateParams) => void>();
let resyncHandler: ((sessionId: string) => void) | null = null;

function setSyncingFlag(sessionId: string, syncing: boolean): void {
  useSubscriptions.setState((state) => {
    const current = Boolean(state.syncing[sessionId]);
    if (current === syncing) return state;
    if (!syncing) {
      const { [sessionId]: _, ...rest } = state.syncing;
      return { syncing: rest };
    }
    return { syncing: { ...state.syncing, [sessionId]: true } };
  });
}

function emitOrdered(params: SessionUpdateParams): void {
  for (const listener of updateListeners) {
    listener(params);
  }
}

function triggerResync(sessionId: string): void {
  const entry = entries.get(sessionId);
  if (entry) {
    entry.syncing = true;
    entry.buffer = [];
    entry.overflowed = false;
  }
  setSyncingFlag(sessionId, true);
  resyncHandler?.(sessionId);
}

/** 注册经过游标与顺序校验的 `session/update` 消费者。 */
export function subscribeSessionUpdate(
  listener: (params: SessionUpdateParams) => void,
): () => void {
  updateListeners.add(listener);
  return () => updateListeners.delete(listener);
}

/** 由 `lifecycle.ts` 注入重同步回调（避免模块循环依赖）。 */
export function setResyncHandler(handler: (sessionId: string) => void): void {
  resyncHandler = handler;
}

/** 该会话当前是否处于同步中或断线未恢复态。 */
export function isSessionSyncing(sessionId: string): boolean {
  if (!sessionId || sessionId === "draft-session") return false;
  return Boolean(useSubscriptions.getState().syncing[sessionId]);
}

/** 获取指定会话当前活跃的订阅 ID 与模式（若已订阅）。 */
export function getSubscription(
  sessionId: string,
): { subscriptionId: string | null; mode: SessionAttachMode } | null {
  const entry = entries.get(sessionId);
  if (!entry) return null;
  return { subscriptionId: entry.subscriptionId, mode: entry.mode };
}

/** 列出当前所有登记过的会话订阅及其模式（供重连后恢复多订阅）。 */
export function activeSubscriptions(): Array<{ sessionId: string; mode: SessionAttachMode }> {
  return [...entries.values()].map((entry) => ({
    sessionId: entry.sessionId,
    mode: entry.mode,
  }));
}

/** 开始一次 `session/attach`：立即进入同步缓冲态，暂存快照就绪前到达的新订阅事件。 */
export function beginAttach(sessionId: string, mode: SessionAttachMode): string | null {
  const previous = entries.get(sessionId);
  const previousSubId = previous?.subscriptionId ?? null;
  entries.set(sessionId, {
    sessionId,
    mode,
    subscriptionId: null,
    epoch: previous?.epoch ?? 0,
    lastSeq: previous?.lastSeq ?? 0,
    syncing: true,
    buffer: [],
    overflowed: false,
  });
  setSyncingFlag(sessionId, true);
  return previousSubId;
}

/**
 * 原子提交快照并按序回放缓冲事件。
 * 返回 `"resync"` 表示快照期间缓冲溢出或出现 seq 缺口，调用方应重新 attach。
 */
export function commitAttach(
  sessionId: string,
  result: SessionAttachResult,
  mode: SessionAttachMode,
  applySnapshot: () => void,
): "committed" | "resync" {
  const entry = entries.get(sessionId);
  const buffered = entry?.buffer ?? [];
  const overflowed = entry?.overflowed ?? false;

  const next: SubscriptionEntry = {
    sessionId,
    mode: result.read_only ? "observe" : mode,
    subscriptionId: result.subscription_id,
    epoch: result.epoch,
    lastSeq: result.seq,
    syncing: false,
    buffer: [],
    overflowed: false,
  };
  entries.set(sessionId, next);

  applySnapshot();

  if (overflowed) {
    triggerResync(sessionId);
    return "resync";
  }

  const relevant = buffered
    .filter(
      (item) =>
        item.subscription_id === result.subscription_id &&
        item.epoch === result.epoch &&
        item.seq > result.seq,
    )
    .sort((a, b) => a.seq - b.seq);

  for (const item of relevant) {
    if (item.seq <= next.lastSeq) continue;
    if (item.seq !== next.lastSeq + 1) {
      triggerResync(sessionId);
      return "resync";
    }
    next.lastSeq = item.seq;
    emitOrdered(item);
    if (item.update.type === "history_reset") {
      triggerResync(sessionId);
      return "resync";
    }
  }

  setSyncingFlag(sessionId, false);
  return "committed";
}

/** 中止未完成的 attach（例如切换会话或分块下载中途取消）：只 detach 新订阅，不 unload 会话。 */
export function abortAttach(sessionId: string, createdSubId?: string | null): void {
  if (createdSubId) {
    void rpc
      .call("session/detach", { session_id: sessionId, subscription_id: createdSubId })
      .catch(() => undefined);
  }
  const entry = entries.get(sessionId);
  if (entry && entry.subscriptionId === null) {
    entries.delete(sessionId);
    setSyncingFlag(sessionId, false);
  }
}

/** 主动解除某会话的订阅（仅调用 `session/detach`，不影响 Core 操作执行）。 */
export function detachSession(sessionId: string): void {
  const entry = entries.get(sessionId);
  entries.delete(sessionId);
  setSyncingFlag(sessionId, false);
  if (entry?.subscriptionId) {
    void rpc
      .call("session/detach", { session_id: sessionId, subscription_id: entry.subscriptionId })
      .catch(() => undefined);
  }
}

/** 仅清理本地订阅记录（用于会话已卸载或删除后，不需再发 `session/detach`）。 */
export function dropSubscription(sessionId: string): void {
  entries.delete(sessionId);
  setSyncingFlag(sessionId, false);
}

/** 连接断开时标记全部已有订阅待重同步，保留当前视图与运行展示，绝不触发 `interruptAll`。 */
export function markAllDisconnected(): void {
  const syncing: Record<string, boolean> = {};
  for (const entry of entries.values()) {
    entry.subscriptionId = null;
    entry.syncing = true;
    entry.buffer = [];
    entry.overflowed = false;
    syncing[entry.sessionId] = true;
  }
  useSubscriptions.setState({ syncing });
}

/** 仅用于测试重置模块级状态。 */
export function resetSubscriptionsForTest(): void {
  entries.clear();
  useSubscriptions.setState({ syncing: {} });
}

function handleRawUpdate(params: SessionUpdateParams): void {
  const entry = entries.get(params.session_id);
  if (!entry) {
    // 未走 attach 的单元测试直接注入的事件照常投递，保持单测兼容性。
    emitOrdered(params);
    return;
  }
  if (entry.syncing) {
    if (entry.buffer.length >= MAX_BUFFER_EVENTS) {
      entry.overflowed = true;
      entry.buffer = [];
      return;
    }
    entry.buffer.push(params);
    return;
  }
  // 丢弃旧订阅或旧 epoch 的过期事件。
  if (
    entry.subscriptionId &&
    params.subscription_id &&
    params.subscription_id !== entry.subscriptionId
  ) {
    return;
  }
  if (params.epoch < entry.epoch) return;
  if (params.epoch > entry.epoch) {
    triggerResync(params.session_id);
    return;
  }
  // 丢弃重复事件。
  if (params.seq <= entry.lastSeq) return;
  // 发现 seq 缺口立即重同步，绝不静默跳帧。
  if (params.seq !== entry.lastSeq + 1) {
    triggerResync(params.session_id);
    return;
  }
  entry.lastSeq = params.seq;
  emitOrdered(params);
  if (params.update.type === "history_reset") {
    triggerResync(params.session_id);
  } else if (params.update.type === "session_unloaded") {
    dropSubscription(params.session_id);
  }
}

function handleLagged(params: SessionSubscriptionLaggedParams): void {
  const entry = entries.get(params.session_id);
  if (!entry) return;
  if (entry.subscriptionId && entry.subscriptionId !== params.subscription_id) return;
  triggerResync(params.session_id);
}

rpc.on("session/update", handleRawUpdate);
rpc.on("session/subscription_lagged", handleLagged);
