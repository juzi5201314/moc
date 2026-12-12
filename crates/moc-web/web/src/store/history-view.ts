// 按读取生命周期隔离，所有条目详情只作 UI 投影，不写进会话和转写 store。
import { useEffect, useState } from "react";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { loadHistoryView } from "@/protocol/history";
import type { HistoryChildPreview, HistoryView, HistoryViewTarget } from "@/protocol/types";
import { viewReadSignal } from "./view-reads";

// 与 Core 的子工具页大小一致，按序号可定位到任意页，不要求先滚过全部历史。
export const HISTORY_CHILD_ROWS = 24;
const MAX_CACHE_BYTES = 8 * 1024 * 1024;
// Core 的分块传输槽被其它连接占满时短暂退避，而不是把每一行都变成重试按钮。
const BUSY_BACKOFF_MS = [200, 400, 800, 1600];
type Pending = {
  promise: Promise<HistoryView>;
  /** 仍在等待结果的可见行数。 */
  holders: number;
  /** 复制、回退和补丁面板等一次性读取不随行卸载，始终要执行。 */
  pinned: boolean;
};
type Cache = {
  bytes: number;
  values: Map<string, { payload: HistoryView; bytes: number }>;
  pending: Map<string, Pending>;
};
const caches = new WeakMap<AbortSignal, Cache>();
// 快速经过多个活动窗口时，不让子页请求占满 Core 的分块传输槽。
const MAX_PENDING_READS = 4;
let running = 0;
const waiting: Array<() => void> = [];

async function withReadSlot<T>(load: () => Promise<T>): Promise<T> {
  if (running < MAX_PENDING_READS) running++;
  else await new Promise<void>((resolve) => waiting.push(resolve));
  try {
    return await load();
  } finally {
    const next = waiting.shift();
    if (next) next();
    else running--;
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

async function fetchView(
  sessionId: string,
  target: HistoryViewTarget,
  signal: AbortSignal,
  pending: Pending,
) {
  let payload = await loadView(sessionId, target, signal);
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
      const chat = payload.chat;
      for (const key of ["entry_changes", "deferred_entries", "result_stats"] as const) {
        if (!page.chat[key]) continue;
        chat[key] ??= {};
        Object.assign(chat[key], page.chat[key]);
      }
      if (page.chat.child_groups) {
        chat.child_groups ??= [];
        chat.child_groups.push(...page.chat.child_groups);
      }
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

function hold(entry: Pending, interest: AbortSignal | undefined) {
  if (!interest) {
    entry.pinned = true;
    return;
  }
  if (interest.aborted) return;
  entry.holders += 1;
  interest.addEventListener("abort", () => (entry.holders -= 1), { once: true });
}

/**
 * 读取并缓存一个只读详情。传入 `interest` 的调用方在不再需要时中止它；
 * 还在排队的读取若已无人等待就直接放弃，快速滚过的行不会拖住当前可见行。
 */
export async function readHistoryView(
  sessionId: string,
  target: HistoryViewTarget,
  interest?: AbortSignal,
): Promise<HistoryView> {
  const signal = viewReadSignal(sessionId);
  if (!signal) throw new Error(t("hist.no_page"));
  let cache = caches.get(signal);
  if (!cache) {
    cache = { bytes: 0, values: new Map(), pending: new Map() };
    caches.set(signal, cache);
  }
  const key = JSON.stringify(target);
  const hit = cache.values.get(key);
  if (hit) {
    cache.values.delete(key);
    cache.values.set(key, hit);
    return hit.payload;
  }
  const current = cache.pending.get(key);
  if (current) {
    hold(current, interest);
    return current.promise;
  }
  const targetCache = cache;
  const entry = { holders: 0, pinned: false } as Pending;
  hold(entry, interest);
  entry.promise = withReadSlot(() => {
    if (!entry.pinned && entry.holders <= 0) {
      // 同步移除，之后的调用方会发起新读取，不会拿到这次放弃的结果。
      if (targetCache.pending.get(key) === entry) targetCache.pending.delete(key);
      return Promise.reject(aborted(interest));
    }
    return fetchView(sessionId, target, signal, entry);
  })
    .then((payload) => {
      signal.throwIfAborted();
      // UTF-16 的 JSON 长度估算常驻字符串大小；单条过大直接由正在显示的视图持有。
      const bytes = 2 * JSON.stringify(payload).length;
      if (bytes <= MAX_CACHE_BYTES) {
        targetCache.values.set(key, { payload, bytes });
        targetCache.bytes += bytes;
        for (const [oldKey, old] of targetCache.values) {
          if (targetCache.bytes <= MAX_CACHE_BYTES) break;
          targetCache.values.delete(oldKey);
          targetCache.bytes -= old.bytes;
        }
      }
      return payload;
    })
    .finally(() => {
      if (targetCache.pending.get(key) === entry) targetCache.pending.delete(key);
    });
  cache.pending.set(key, entry);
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
    payload: current?.payload,
    error: current?.error,
    retry: () => {
      setRequest(undefined);
      setAttempt((n) => n + 1);
    },
  };
}
