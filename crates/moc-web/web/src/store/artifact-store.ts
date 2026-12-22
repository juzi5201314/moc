// 会话级产物（widget / sketch 等 `artifact://` 资源）的共享 Zustand 缓存与热刷新工厂。
// 每次调用独立分配 store 与 loadSeq，保持各自有界 LRU 上限、会话清理与 session/update 监听。

import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type { ResourceReadResult, SessionUpdateParams } from "@/protocol/types";
import { registerSessionCleanup } from "./session-cleanup";

export type ArtifactEntry = {
  sessionId: string;
  uri: string;
  content?: string;
  modifiedMs?: number | null;
  loading: boolean;
  error?: string;
};

export type ArtifactStoreState = {
  entries: Record<string, ArtifactEntry>;
};

export type CreateArtifactStoreOptions = {
  isArtifactUri: (uri: string) => boolean;
  nonUtf8Error: string;
  cacheLimit?: number;
};

/** 默认有界 LRU 缓存上限，避免长会话切页后产物正文无限常驻内存。 */
const DEFAULT_CACHE_LIMIT = 48;

export function artifactKey(sessionId: string, uri: string): string {
  return `${sessionId}\n${uri}`;
}

/** 创建隔离的会话级产物缓存 store，并自动注册会话清理与 `session/update` 热刷新监听。 */
export function createArtifactStore({
  isArtifactUri,
  nonUtf8Error,
  cacheLimit = DEFAULT_CACHE_LIMIT,
}: CreateArtifactStoreOptions) {
  const loadSeq = new Map<string, number>();

  const useStore = create<ArtifactStoreState>()(() => ({
    entries: {},
  }));

  function putEntry(key: string, entry: ArtifactEntry): void {
    useStore.setState((state) => {
      const next = { ...state.entries };
      // LRU：先删后插把刚访问项移到末尾，超出上限时淘汰最旧键。
      delete next[key];
      next[key] = entry;
      const keys = Object.keys(next);
      if (keys.length > cacheLimit) {
        for (const stale of keys.slice(0, keys.length - cacheLimit)) {
          delete next[stale];
        }
      }
      return { entries: next };
    });
  }

  /** 释放指定会话缓存的产物条目与序列号记录。 */
  function dropSession(sessionId: string): void {
    const prefix = `${sessionId}\n`;
    for (const key of loadSeq.keys()) {
      if (key.startsWith(prefix)) loadSeq.delete(key);
    }
    useStore.setState((state) => {
      let changed = false;
      const next: Record<string, ArtifactEntry> = {};
      for (const [key, entry] of Object.entries(state.entries)) {
        if (entry.sessionId === sessionId) {
          changed = true;
        } else {
          next[key] = entry;
        }
      }
      return changed ? { entries: next } : state;
    });
  }

  /** 读取或刷新指定会话的产物；内容与修改时间未变时不触发无意义重渲染。 */
  async function load(
    sessionId: string,
    uri: string,
    options?: { silent?: boolean },
  ): Promise<void> {
    if (!sessionId || !isArtifactUri(uri)) return;
    const key = artifactKey(sessionId, uri);
    const prev = useStore.getState().entries[key];
    const seq = (loadSeq.get(key) ?? 0) + 1;
    loadSeq.set(key, seq);
    const isLatest = () => loadSeq.get(key) === seq;

    if (!options?.silent || !prev) {
      putEntry(key, {
        sessionId,
        uri,
        content: prev?.content,
        modifiedMs: prev?.modifiedMs,
        loading: !prev?.content,
        error: undefined,
      });
    }

    try {
      const result = await rpc.call<ResourceReadResult>("resource/read", {
        session_id: sessionId,
        uri,
      });
      if (!isLatest()) return;
      if (result.encoding !== "utf8" || typeof result.content !== "string") {
        putEntry(key, {
          sessionId,
          uri,
          loading: false,
          error: nonUtf8Error,
        });
        return;
      }
      const latest = useStore.getState().entries[key];
      if (
        latest &&
        !latest.loading &&
        !latest.error &&
        latest.content === result.content &&
        latest.modifiedMs === result.modified_ms
      ) {
        return;
      }
      putEntry(key, {
        sessionId,
        uri,
        content: result.content,
        modifiedMs: result.modified_ms,
        loading: false,
        error: undefined,
      });
    } catch (error) {
      if (!isLatest()) return;
      const message = error instanceof Error ? error.message : String(error);
      putEntry(key, {
        sessionId,
        uri,
        content: prev?.content,
        modifiedMs: prev?.modifiedMs,
        loading: false,
        error: message,
      });
    }
  }

  /** 静默重查指定会话已缓存的所有产物（或仅重查命中的 URI）。 */
  function refresh(sessionId: string, uris?: Iterable<string>): void {
    const entries = useStore.getState().entries;
    const filter = uris ? new Set(uris) : null;
    for (const entry of Object.values(entries)) {
      if (entry.sessionId !== sessionId) continue;
      if (filter && !filter.has(entry.uri)) continue;
      void load(sessionId, entry.uri, { silent: true });
    }
  }

  registerSessionCleanup(dropSession);

  rpc.on("session/update", ({ session_id: sessionId, update }: SessionUpdateParams) => {
    if (update.type === "prompt_finished") {
      refresh(sessionId);
      return;
    }
    if (
      update.type === "tool_finished" &&
      update.status === "completed" &&
      (update.name === "write" || update.name === "edit")
    ) {
      const touched = (update.diff?.files ?? [])
        .map((file) => file.path)
        .filter((path) => isArtifactUri(path));
      if (touched.length > 0) {
        refresh(sessionId, touched);
      }
    }
  });

  return {
    useStore,
    putEntry,
    dropSession,
    load,
    refresh,
  };
}
