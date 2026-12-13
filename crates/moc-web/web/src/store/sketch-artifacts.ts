// 会话级矢量画板产物（`artifact://sketches/<name>.json`）的缓存、热刷新与不可变版本保存。

import { create } from "zustand";
import { allocateNextSketchUri, isSketchArtifactUri } from "@/lib/sketch-uri";
import { rpc } from "@/protocol/client";
import type {
  ResourceListResult,
  ResourceReadResult,
  ResourceWriteResult,
  SessionUpdateParams,
} from "@/protocol/types";
import { registerSessionCleanup } from "./session-cleanup";

export type SketchArtifactEntry = {
  sessionId: string;
  uri: string;
  content?: string;
  modifiedMs?: number | null;
  loading: boolean;
  error?: string;
};

type SketchArtifactsState = {
  entries: Record<string, SketchArtifactEntry>;
};

const CACHE_LIMIT = 48;
const loadSeq = new Map<string, number>();

export function sketchArtifactKey(sessionId: string, uri: string): string {
  return `${sessionId}\n${uri}`;
}

export const useSketchArtifacts = create<SketchArtifactsState>()(() => ({
  entries: {},
}));

function putEntry(key: string, entry: SketchArtifactEntry): void {
  useSketchArtifacts.setState((state) => {
    const next = { ...state.entries };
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

/** 释放指定会话缓存的矢量画板产物与序列号记录。 */
export function dropSessionSketchArtifacts(sessionId: string): void {
  const prefix = `${sessionId}\n`;
  for (const key of loadSeq.keys()) {
    if (key.startsWith(prefix)) loadSeq.delete(key);
  }
  useSketchArtifacts.setState((state) => {
    let changed = false;
    const next: Record<string, SketchArtifactEntry> = {};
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

registerSessionCleanup(dropSessionSketchArtifacts);

/** 读取或刷新指定会话的 `artifact://sketches/<name>.json`；内容未变时不触发无意义重渲染。 */
export async function loadSketchArtifact(
  sessionId: string,
  uri: string,
  options?: { silent?: boolean },
): Promise<void> {
  if (!sessionId || !isSketchArtifactUri(uri)) return;
  const key = sketchArtifactKey(sessionId, uri);
  const prev = useSketchArtifacts.getState().entries[key];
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
        error: "Sketch artifact is not a readable UTF-8 JSON file.",
      });
      return;
    }
    const latest = useSketchArtifacts.getState().entries[key];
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

/** 静默重查指定会话已缓存的所有 sketch 产物（或仅重查命中的 URI）。 */
export function refreshSketchArtifacts(sessionId: string, uris?: Iterable<string>): void {
  const entries = useSketchArtifacts.getState().entries;
  const filter = uris ? new Set(uris) : null;
  for (const entry of Object.values(entries)) {
    if (entry.sessionId !== sessionId) continue;
    if (filter && !filter.has(entry.uri)) continue;
    void loadSketchArtifact(sessionId, entry.uri, { silent: true });
  }
}

/**
 * 以不可变新版本快照落盘至 `artifact://sketches/<base>-vN.json`（严格 `create_only: true` 防覆盖旧历史）。
 * 若极端并发下发生版本撞车，最多自动递增重试 8 次。
 */
export async function saveNextSketchVersion(
  sessionId: string,
  content: string,
  options?: {
    baseUri?: string;
    title?: string;
    defaultBase?: string;
  },
): Promise<ResourceWriteResult> {
  const existingUris = new Set<string>();
  try {
    const listed = await rpc.call<ResourceListResult>("resource/list", {
      session_id: sessionId,
      uri: "artifact://sketches",
    });
    for (const entry of listed.entries) {
      if (entry.kind === "file") existingUris.add(entry.uri);
    }
  } catch {
    // 首次写入时目录可能尚未创建，忽略列举失败直接从 v1/v2 开始分配
  }

  for (let attempt = 0; attempt < 8; attempt++) {
    const candidate = allocateNextSketchUri(
      {
        baseUri: options?.baseUri,
        title: options?.title,
        defaultBase: options?.defaultBase,
      },
      existingUris,
    );
    try {
      const saved = await rpc.call<ResourceWriteResult>("resource/write", {
        session_id: sessionId,
        uri: candidate,
        content,
        create_only: true,
      });
      putEntry(sketchArtifactKey(sessionId, saved.uri), {
        sessionId,
        uri: saved.uri,
        content,
        modifiedMs: saved.modified_ms,
        loading: false,
        error: undefined,
      });
      return saved;
    } catch (error) {
      const msg = error instanceof Error ? error.message : String(error);
      if (msg.includes("E_ALREADY_EXISTS") || msg.includes("already exists")) {
        existingUris.add(candidate);
        continue;
      }
      throw error;
    }
  }
  throw new Error("Unable to allocate a unique sketch version filename");
}

rpc.on("session/update", ({ session_id: sessionId, update }: SessionUpdateParams) => {
  if (update.type === "prompt_finished") {
    refreshSketchArtifacts(sessionId);
    return;
  }
  if (
    update.type === "tool_finished" &&
    update.status === "completed" &&
    (update.name === "write" || update.name === "edit")
  ) {
    const touched = (update.diff?.files ?? [])
      .map((file) => file.path)
      .filter((path) => isSketchArtifactUri(path));
    if (touched.length > 0) {
      refreshSketchArtifacts(sessionId, touched);
    }
  }
});
