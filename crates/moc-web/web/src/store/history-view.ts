// 按读取生命周期隔离，所有条目详情只作 UI 投影，不写进会话和转写 store。
import { useEffect, useState } from "react";
import { ByteCache } from "@/lib/byte-cache";
import { FOREGROUND_BYTES, TURNS_PER_PAGE } from "@/lib/history-window";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { loadHistoryView } from "@/protocol/history";
import type {
  ChatHistoryPreview,
  HistoryChildPreview,
  HistoryView,
  HistoryViewTarget,
  HistoryWork,
} from "@/protocol/types";
import { viewReadSignal } from "./view-reads";

/** 构造工作段分页读取目标（预热与组件渲染共用，保证 JSON 缓存键严格一致）。 */
export function historyWorkTarget(work: HistoryWork, offset: number, end?: number) {
  return {
    kind: "work",
    first_id: work.first_id,
    last_id: work.last_id,
    offset,
    ...(end === undefined ? {} : { end_offset: end }),
  } as const;
}

/** 构造历史轮次分页读取目标（预热与 HistoryWindow 共用，保证 JSON 缓存键严格一致）。 */
export function historyTurnPageTarget(beforeId: string, count: number, page: number) {
  return {
    kind: "turns" as const,
    before_id: beforeId,
    offset: page * TURNS_PER_PAGE,
    count: Math.min(TURNS_PER_PAGE, count - page * TURNS_PER_PAGE),
  };
}

// 与 Core 的子工具页大小一致，按序号可定位到任意页，不要求先滚过全部历史。
export const HISTORY_CHILD_ROWS = 24;
const MIB = 1024 * 1024;
type Cached = { sessionId: string; payload: HistoryView };
// 全部标签共享预算。挂载中的行自行持有当前页，淘汰缓存不会卸载可见内容。
const foreground = new ByteCache<Cached>(FOREGROUND_BYTES);
const background = new ByteCache<Cached>(8 * MIB);
const details = new ByteCache<Cached>(8 * MIB);
const viewers = new Map<string, number>();
let turnLatency = 180;

export function historyLatency() {
  return turnLatency;
}

export function watchHistory(sessionId: string) {
  const count = viewers.get(sessionId) ?? 0;
  viewers.set(sessionId, count + 1);
  if (!count) background.moveWhere((item) => item.sessionId === sessionId, foreground);
  return () => {
    const remaining = (viewers.get(sessionId) ?? 1) - 1;
    if (remaining > 0) viewers.set(sessionId, remaining);
    else {
      viewers.delete(sessionId);
      foreground.moveWhere((item) => item.sessionId === sessionId, background);
    }
  };
}

function cacheFor(sessionId: string, kind: HistoryViewTarget["kind"]) {
  if (kind !== "turns") return details;
  return viewers.has(sessionId) ? foreground : background;
}

/** 读取已缓存的历史视图；`turns` 在切换过渡期可能尚未完成前后台迁移，顺带回退查另一桶避免首帧 miss。 */
function getCachedView(
  sessionId: string,
  kind: HistoryViewTarget["kind"],
  key: string,
  peek = false,
) {
  const primary = cacheFor(sessionId, kind);
  const hit = peek ? primary.peek(key) : primary.get(key);
  if (hit || kind !== "turns") return hit;
  const secondary = primary === foreground ? background : foreground;
  return peek ? secondary.peek(key) : secondary.get(key);
}
// Core 的分块传输槽被其它连接占满时短暂退避，而不是把每一行都变成重试按钮。
const BUSY_BACKOFF_MS = [200, 400, 800, 1600];
type Pending = {
  promise: Promise<HistoryView>;
  /** 仍在等待结果的可见行数。 */
  holders: number;
  /** 复制、回退和补丁面板等一次性读取不随行卸载，始终要执行。 */
  pinned: boolean;
  prefetch: boolean;
};
const requests = new WeakMap<AbortSignal, Map<string, Pending>>();
// 快速经过多个活动窗口时，不让子页请求占满 Core 的分块传输槽。
const MAX_PENDING_READS = 4;
let running = 0;
const waiting = new Map<Pending, PromiseWithResolvers<void>>();

// 预取最多使用一半并发。已排队的预取一旦进入视口，原地提升优先级并复用同一请求。
function dispatchRead() {
  if (running >= MAX_PENDING_READS) return;
  let next: Pending | undefined;
  for (const entry of waiting.keys()) {
    if (!entry.prefetch) {
      next = entry;
      break;
    }
    if (running < MAX_PENDING_READS / 2) next ??= entry;
  }
  if (!next) return;
  running++;
  waiting.get(next)?.resolve();
  waiting.delete(next);
}

function cancelWaiting(entry: Pending, signal: AbortSignal) {
  const slot = waiting.get(entry);
  if (!slot) return false;
  waiting.delete(entry);
  slot.reject(aborted(signal));
  return true;
}

async function withReadSlot<T>(entry: Pending, load: () => Promise<T>): Promise<T> {
  const limit = entry.prefetch ? MAX_PENDING_READS / 2 : MAX_PENDING_READS;
  if (running < limit) running++;
  else {
    const slot = Promise.withResolvers<void>();
    waiting.set(entry, slot);
    await slot.promise;
  }
  try {
    return await load();
  } finally {
    running--;
    dispatchRead();
  }
}

function aborted(signal?: AbortSignal): unknown {
  return signal?.reason ?? new DOMException("Aborted", "AbortError");
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted) return Promise.reject(aborted(signal));
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      window.clearTimeout(timer);
      reject(aborted(signal));
    };
    const timer = window.setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

async function loadView(sessionId: string, target: HistoryViewTarget, signal: AbortSignal) {
  for (let attempt = 0; ; attempt += 1) {
    try {
      return await loadHistoryView(rpc, sessionId, target, signal);
    } catch (error) {
      signal.throwIfAborted();
      const busy = error instanceof RpcError && error.code === ErrorCode.SessionBusy;
      if (!busy || attempt >= BUSY_BACKOFF_MS.length) throw error;
      await sleep(BUSY_BACKOFF_MS[attempt], signal);
    }
  }
}

function mergeChat(chat: ChatHistoryPreview, page: ChatHistoryPreview) {
  chat.preview_bytes = (chat.preview_bytes ?? 0) + (page.preview_bytes ?? 0);
  for (const key of ["folded_work", "entry_changes", "deferred_entries", "result_stats"] as const) {
    if (!page[key]) continue;
    chat[key] ??= {};
    Object.assign(chat[key], page[key]);
  }
  if (page.child_groups) {
    chat.child_groups ??= [];
    chat.child_groups.push(...page.child_groups);
  }
}

async function fetchView(
  sessionId: string,
  target: HistoryViewTarget,
  signal: AbortSignal,
  pending: Pending,
) {
  let payload = await loadView(sessionId, target, signal);
  if (target.kind === "turns") {
    if (payload.kind !== "turns") throw new Error(t("hist.type_changed"));
    if (!payload.next_cursor) return payload;
    // 单个窗口超出传输上限时向前续读，最后仅拼接该窗口，不扫描已浏览的历史。
    const pages = [payload.entries];
    const seen = new Set<string>();
    while (payload.next_cursor) {
      if (!pending.pinned && !pending.holders) throw aborted();
      const cursor = payload.next_cursor;
      if (seen.has(cursor)) throw new Error(t("hist.gap"));
      seen.add(cursor);
      const page = await loadView(sessionId, { ...target, cursor }, signal);
      if (page.kind !== "turns") throw new Error(t("hist.type_changed"));
      pages.push(page.entries);
      mergeChat(payload.chat, page.chat);
      payload.next_cursor = page.next_cursor;
    }
    payload.entries = pages.reverse().flat();
    return payload;
  }
  if (target.kind === "work") {
    if (payload.kind !== "work") throw new Error(t("hist.type_changed"));
    // 分页只在展开或复制时发生，收起后没有其它读者就停止续读。按原序合并以配对跨页工具。
    while (payload.next_offset != null) {
      if (!pending.pinned && !pending.holders) throw aborted();
      const offset = payload.next_offset;
      const page = await loadView(sessionId, { ...target, offset }, signal);
      if (page.kind !== "work" || (page.next_offset != null && page.next_offset <= offset)) {
        throw new Error(t("hist.gap"));
      }
      payload.entries.push(...page.entries);
      mergeChat(payload.chat, page.chat);
      payload.next_offset = page.next_offset;
    }
    return payload;
  }
  if (target.kind !== "children" || payload.kind !== "children") return payload;
  const items: HistoryChildPreview[] = payload.items.slice();
  let next = payload.next_offset ?? null;
  // 超出字节预算时服务端会少发几条，补齐当前窗口需要的同一页，而非预取之后的窗口。
  while (next !== null && items.length < HISTORY_CHILD_ROWS) {
    payload = await loadView(sessionId, { ...target, offset: next }, signal);
    if (
      payload.kind !== "children" ||
      (payload.next_offset != null && payload.next_offset <= next)
    ) {
      throw new Error(t("hist.gap"));
    }
    items.push(...payload.items);
    next = payload.next_offset ?? null;
  }
  return {
    kind: "children" as const,
    items: items.slice(0, HISTORY_CHILD_ROWS),
    next_offset: next,
  };
}

function hold(active: Map<string, Pending>, key: string, entry: Pending, interest?: AbortSignal) {
  if (!interest) {
    entry.pinned = true;
    return;
  }
  entry.holders += 1;
  interest.addEventListener(
    "abort",
    () => {
      entry.holders -= 1;
      // 同一帧可以先离开再回到原页。同步清除已放弃的请求，避免复用它的拒绝结果。
      if (!entry.holders && !entry.pinned && cancelWaiting(entry, interest)) active.delete(key);
    },
    { once: true },
  );
}

/**
 * 读取并缓存一个只读详情。传入 `interest` 的调用方在不再需要时中止它；
 * 还在排队的读取若已无人等待就直接放弃，快速滚过的行不会拖住当前可见行。
 */
export async function readHistoryView(
  sessionId: string,
  target: HistoryViewTarget,
  interest?: AbortSignal,
  prefetch = false,
): Promise<HistoryView> {
  interest?.throwIfAborted();
  const signal = viewReadSignal(sessionId);
  if (!signal) throw new Error(t("hist.no_page"));
  let pending = requests.get(signal);
  if (!pending) {
    const reads = new Map<string, Pending>();
    pending = reads;
    requests.set(signal, reads);
    signal.addEventListener(
      "abort",
      () => {
        for (const entry of reads.values()) cancelWaiting(entry, signal);
        for (const cache of [foreground, background, details]) {
          cache.moveWhere((item) => item.sessionId === sessionId);
        }
      },
      { once: true },
    );
  }
  const key = JSON.stringify([sessionId, target]);
  const hit = getCachedView(sessionId, target.kind, key);
  if (hit) return hit.payload;
  const current = pending.get(key);
  if (current) {
    hold(pending, key, current, interest);
    if (!prefetch && current.prefetch) {
      current.prefetch = false;
      dispatchRead();
    }
    return current.promise;
  }
  const active = pending;
  let started: number;
  const entry = { holders: 0, pinned: false, prefetch } as Pending;
  hold(active, key, entry, interest);
  entry.promise = withReadSlot(entry, () => {
    if (!entry.pinned && entry.holders <= 0) {
      // 同步移除，之后的调用方会发起新读取，不会拿到这次放弃的结果。
      if (active.get(key) === entry) active.delete(key);
      return Promise.reject(aborted(interest));
    }
    started = performance.now();
    return fetchView(sessionId, target, signal, entry);
  })
    .then((payload) => {
      signal.throwIfAborted();
      if (target.kind === "turns") {
        turnLatency = turnLatency * 0.75 + (performance.now() - started) * 0.25;
      }
      // 窗口使用 Core 已计量的投影字节数，避免在主线程再次序列化整页。
      const projected =
        payload.kind === "turns" || payload.kind === "work"
          ? payload.chat.preview_bytes
          : undefined;
      const bytes = 2 * (projected ?? JSON.stringify(payload).length) + 256;
      cacheFor(sessionId, target.kind).set(key, { sessionId, payload }, bytes + 2 * key.length);
      return payload;
    })
    .finally(() => {
      if (active.get(key) === entry) active.delete(key);
    });
  active.set(key, entry);
  return entry.promise;
}

type ViewRequest = { key: string; signal: AbortSignal; payload?: HistoryView; error?: unknown };

/** 任一行离开窗口只解除订阅；共享的同页读取仍可供其它可见行使用。 */
export function useHistoryView(sessionId: string, target: HistoryViewTarget | undefined) {
  const key = target === undefined ? "" : JSON.stringify(target);
  const signal = viewReadSignal(sessionId);
  const [request, setRequest] = useState<ViewRequest>();
  const [attempt, setAttempt] = useState(0);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 手动重试同一个定位符
  useEffect(() => {
    if (!key || !signal) {
      setRequest(undefined);
      return;
    }
    const interest = new AbortController();
    readHistoryView(sessionId, JSON.parse(key) as HistoryViewTarget, interest.signal).then(
      (payload) => {
        if (!interest.signal.aborted && !signal.aborted) setRequest({ key, signal, payload });
      },
      (error) => {
        if (!interest.signal.aborted && !signal.aborted) setRequest({ key, signal, error });
      },
    );
    return () => interest.abort();
  }, [sessionId, key, signal, attempt]);
  const current = request?.key === key && request.signal === signal ? request : undefined;
  return {
    payload:
      current?.payload ??
      (target && signal
        ? getCachedView(sessionId, target.kind, JSON.stringify([sessionId, target]), true)?.payload
        : undefined),
    error: current?.error,
    retry: () => {
      setRequest(undefined);
      setAttempt((n) => n + 1);
    },
  };
}
