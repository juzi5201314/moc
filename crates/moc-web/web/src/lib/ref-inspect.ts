// `resource/inspect` 的会话 / 草稿目录级缓存：输入框、用户消息与 Markdown 共用，同一 token 30 秒内只查一次，
// 同一轮渲染里新出现的 token 合并成一次批量请求。

import { useEffect, useSyncExternalStore } from "react";
import { rpc } from "@/protocol/client";
import type {
  ResourceInspectParams,
  ResourceInspectResult,
  ResourceRefInfo,
} from "@/protocol/types";

type Entry = {
  info: ResourceRefInfo | null;
  /** true 表示 core 已明确回复存在或不存在；false 表示传输失败/离线，不视为已确认无效。 */
  confirmed: boolean;
  at: number;
};

export type RefLookupState =
  | { status: "valid"; info: ResourceRefInfo }
  | { status: "invalid" }
  | { status: "pending" };

const TTL_MS = 30_000;
const ERROR_TTL_MS = 5_000;
const MAX_SCOPES = 16;
const MAX_TOKENS_PER_SCOPE = 256;
const cache = new Map<string, Map<string, Entry>>();
const pending = new Map<string, Set<string>>();
const inflight = new Set<string>();
const listeners = new Set<() => void>();
let version = 0;

function notify() {
  version += 1;
  for (const listener of listeners) listener();
}

/** 释放指定会话的资源引用缓存，供关闭/删除/LRU 淘汰会话时调用。 */
export function dropSessionRefInspect(sessionId: string): void {
  const scopeKey = `session:${sessionId}`;
  cache.delete(scopeKey);
  pending.delete(scopeKey);
  const prefix = `${scopeKey}\n`;
  for (const key of inflight) {
    if (key.startsWith(prefix)) inflight.delete(key);
  }
}

type RefScope = Pick<ResourceInspectParams, "session_id" | "cwd">;

function flush(scopeKey: string, scope: RefScope) {
  const tokens = [...(pending.get(scopeKey) ?? [])];
  pending.delete(scopeKey);
  if (tokens.length === 0) return;
  for (const token of tokens) inflight.add(`${scopeKey}\n${token}`);
  const done = (infos: (ResourceRefInfo | null)[], confirmed: boolean) => {
    let entries = cache.get(scopeKey);
    if (entries) {
      cache.delete(scopeKey);
    } else {
      entries = new Map<string, Entry>();
    }
    cache.set(scopeKey, entries);
    while (cache.size > MAX_SCOPES) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
    const at = Date.now();
    tokens.forEach((token, index) => {
      inflight.delete(`${scopeKey}\n${token}`);
      entries.delete(token);
      entries.set(token, { info: infos[index] ?? null, confirmed, at });
    });
    while (entries.size > MAX_TOKENS_PER_SCOPE) {
      const oldest = entries.keys().next().value;
      if (oldest === undefined) break;
      entries.delete(oldest);
    }
    notify();
  };
  rpc
    .call<ResourceInspectResult>("resource/inspect", { ...scope, refs: tokens })
    .then((result) => done(result.refs, true))
    .catch(() => done([], false));
}

function request(scopeKey: string, tokens: readonly string[], scope: RefScope) {
  const entries = cache.get(scopeKey);
  const now = Date.now();
  const missing = tokens.filter((token) => {
    const entry = entries?.get(token);
    const ttl = entry?.confirmed ? TTL_MS : ERROR_TTL_MS;
    return (!entry || now - entry.at > ttl) && !inflight.has(`${scopeKey}\n${token}`);
  });
  if (missing.length === 0) return;
  const queued = pending.get(scopeKey);
  if (queued) {
    for (const token of missing) queued.add(token);
    return;
  }
  pending.set(scopeKey, new Set(missing));
  queueMicrotask(() => flush(scopeKey, scope));
}

/** 查询资源引用明细，区分「已确认有效 / 已确认不存在 / 待定或离线」。 */
export function useRefLookup(
  sessionId: string | null,
  tokens: readonly string[],
  cwd?: string,
): (token: string) => RefLookupState {
  useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => version,
  );
  const key = tokens.join("\n");
  let scopeKey: string | null = null;
  if (sessionId) scopeKey = `session:${sessionId}`;
  else if (cwd !== undefined) scopeKey = `cwd:${cwd}`;
  // biome-ignore lint/correctness/useExhaustiveDependencies: key 是 tokens 的内容指纹
  useEffect(() => {
    if (scopeKey && tokens.length > 0) {
      request(scopeKey, tokens, sessionId ? { session_id: sessionId } : { cwd });
    }
  }, [scopeKey, sessionId, cwd, key]);
  return (token) => {
    if (!scopeKey) return { status: "pending" };
    const entry = cache.get(scopeKey)?.get(token);
    if (!entry) return { status: "pending" };
    if (entry.info) return { status: "valid", info: entry.info };
    return entry.confirmed ? { status: "invalid" } : { status: "pending" };
  };
}

/** 查询资源引用：`undefined` 表示还没有结果，`null` 表示无效；草稿通过 cwd 校验路径与技能。 */
export function useRefInfo(
  sessionId: string | null,
  tokens: readonly string[],
  cwd?: string,
): (token: string) => ResourceRefInfo | null | undefined {
  const lookup = useRefLookup(sessionId, tokens, cwd);
  return (token) => {
    const state = lookup(token);
    if (state.status === "pending") return undefined;
    return state.status === "valid" ? state.info : null;
  };
}

/** 清空会话校验缓存（供单元测试隔离使用）。 */
export function clearRefInspectCache(): void {
  cache.clear();
  pending.clear();
  inflight.clear();
  notify();
}
