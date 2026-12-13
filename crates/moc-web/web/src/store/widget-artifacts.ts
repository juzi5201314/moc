// 会话级交互组件产物（`artifact://widgets/<name>.html`）的轻量缓存与热刷新 store。
// 通过现有 `resource/read` RPC 拉取，并在 `write` / `edit` 完成或本轮结束时自动静默检查更新。

import { create } from "zustand";
import { isWidgetArtifactUri } from "@/components/ai-elements/widget-fence";
import { rpc } from "@/protocol/client";
import type { ResourceReadResult, SessionUpdateParams } from "@/protocol/types";
import { registerSessionCleanup } from "./session-cleanup";

export type WidgetArtifactEntry = {
  sessionId: string;
  uri: string;
  content?: string;
  modifiedMs?: number | null;
  loading: boolean;
  error?: string;
};

type WidgetArtifactsState = {
  entries: Record<string, WidgetArtifactEntry>;
};

/** 有界 LRU 缓存上限，避免长会话切页后 HTML 字符串无限常驻内存。 */
const CACHE_LIMIT = 48;

const loadSeq = new Map<string, number>();

export function widgetArtifactKey(sessionId: string, uri: string): string {
  return `${sessionId}\n${uri}`;
}

export const useWidgetArtifacts = create<WidgetArtifactsState>()(() => ({
  entries: {},
}));

function putEntry(key: string, entry: WidgetArtifactEntry): void {
  useWidgetArtifacts.setState((state) => {
    const next = { ...state.entries };
    // LRU：先删后插把刚访问项移到末尾，超出上限时淘汰最旧键。
    delete next[key];
    next[key] = entry;
    const keys = Object.keys(next);
    if (keys.length > CACHE_LIMIT) {
      for (const stale of keys.slice(0, keys.length - CACHE_LIMIT)) {
        delete next[stale];
      }
    }
    return { entries: next };
  });
}

/** 释放指定会话缓存的交互组件产物与序列号记录。 */
export function dropSessionWidgetArtifacts(sessionId: string): void {
  const prefix = `${sessionId}\n`;
  for (const key of loadSeq.keys()) {
    if (key.startsWith(prefix)) loadSeq.delete(key);
  }
  useWidgetArtifacts.setState((state) => {
    let changed = false;
    const next: Record<string, WidgetArtifactEntry> = {};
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

registerSessionCleanup(dropSessionWidgetArtifacts);

/** 读取或刷新指定会话的 `artifact://widgets/<name>.html`；内容未变时不触发无意义重渲染。 */
export async function loadWidgetArtifact(
  sessionId: string,
  uri: string,
  options?: { silent?: boolean },
): Promise<void> {
  if (!sessionId || !isWidgetArtifactUri(uri)) return;
  const key = widgetArtifactKey(sessionId, uri);
  const prev = useWidgetArtifacts.getState().entries[key];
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
        error: "Widget artifact is not a readable UTF-8 HTML file.",
      });
      return;
    }
    const latest = useWidgetArtifacts.getState().entries[key];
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

/** 静默重查指定会话已缓存的所有 widget 产物（或仅重查命中的 URI）。 */
export function refreshWidgetArtifacts(sessionId: string, uris?: Iterable<string>): void {
  const entries = useWidgetArtifacts.getState().entries;
  const filter = uris ? new Set(uris) : null;
  for (const entry of Object.values(entries)) {
    if (entry.sessionId !== sessionId) continue;
    if (filter && !filter.has(entry.uri)) continue;
    void loadWidgetArtifact(sessionId, entry.uri, { silent: true });
  }
}

rpc.on("session/update", ({ session_id: sessionId, update }: SessionUpdateParams) => {
  if (update.type === "prompt_finished") {
    refreshWidgetArtifacts(sessionId);
    return;
  }
  if (
    update.type === "tool_finished" &&
    update.status === "completed" &&
    (update.name === "write" || update.name === "edit")
  ) {
    const touched = (update.diff?.files ?? [])
      .map((file) => file.path)
      .filter((path) => isWidgetArtifactUri(path));
    if (touched.length > 0) {
      refreshWidgetArtifacts(sessionId, touched);
    }
  }
});
