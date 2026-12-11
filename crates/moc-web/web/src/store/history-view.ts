// 按读取生命周期隔离，所有条目详情只作 UI 投影，不写进会话和转写 store。
import { useEffect, useState } from "react";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import { loadHistoryView } from "@/protocol/history";
import type { HistoryChildPreview, HistoryView, HistoryViewTarget } from "@/protocol/types";
import { viewReadSignal } from "./view-reads";

// 与 Core 的子工具页大小一致，按序号可定位到任意页，不要求先滚过全部历史。
export const HISTORY_CHILD_ROWS = 24;
const MAX_CACHE_BYTES = 8 * 1024 * 1024;
type Cache = {
  bytes: number;
  values: Map<string, { payload: HistoryView; bytes: number }>;
  pending: Map<string, Promise<HistoryView>>;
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

async function fetchView(sessionId: string, target: HistoryViewTarget, signal: AbortSignal) {
  let payload = await loadHistoryView(rpc, sessionId, target, signal);
  if (target.kind !== "children" || payload.kind !== "children") return payload;
  const items: HistoryChildPreview[] = payload.items.slice();
  let next = payload.next_offset ?? null;
  // 超出字节预算时服务端会少发几条，补齐当前窗口需要的同一页，而非预取之后的窗口。
  while (next !== null && items.length < HISTORY_CHILD_ROWS) {
    payload = await loadHistoryView(rpc, sessionId, { ...target, offset: next }, signal);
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

export async function readHistoryView(
  sessionId: string,
  target: HistoryViewTarget,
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
  if (current) return current;
  const targetCache = cache;
  const pending = withReadSlot(() => fetchView(sessionId, target, signal))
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
    .finally(() => targetCache.pending.delete(key));
  cache.pending.set(key, pending);
  return pending;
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
    let subscribed = true;
    readHistoryView(sessionId, JSON.parse(key) as HistoryViewTarget).then(
      (payload) => {
        if (subscribed && !signal.aborted) setRequest({ key, signal, payload });
      },
      (error) => {
        if (subscribed && !signal.aborted) setRequest({ key, signal, error });
      },
    );
    return () => {
      subscribed = false;
    };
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
