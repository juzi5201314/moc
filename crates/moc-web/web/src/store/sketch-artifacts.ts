// 会话级矢量画板产物（`artifact://sketches/<name>.json`）的缓存、热刷新与不可变版本保存。

import { allocateNextSketchUri, isSketchArtifactUri } from "@/lib/sketch-uri";
import { rpc } from "@/protocol/client";
import type { ResourceListResult, ResourceWriteResult } from "@/protocol/types";
import { type ArtifactEntry, artifactKey, createArtifactStore } from "./artifact-store";

export type SketchArtifactEntry = ArtifactEntry;

export const sketchArtifactKey = artifactKey;

const sketchArtifacts = createArtifactStore({
  isArtifactUri: isSketchArtifactUri,
  nonUtf8Error: "Sketch artifact is not a readable UTF-8 JSON file.",
});

export const useSketchArtifacts = sketchArtifacts.useStore;

/** 释放指定会话缓存的矢量画板产物与序列号记录。 */
export const dropSessionSketchArtifacts = sketchArtifacts.dropSession;

/** 读取或刷新指定会话的 `artifact://sketches/<name>.json`；内容未变时不触发无意义重渲染。 */
export const loadSketchArtifact = sketchArtifacts.load;

/** 静默重查指定会话已缓存的所有 sketch 产物（或仅重查命中的 URI）。 */
export const refreshSketchArtifacts = sketchArtifacts.refresh;

/**
 * 以不可变新版本快照写入 `artifact://sketches/<base>-vN.json`（严格 `create_only: true` 防覆盖旧历史）。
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
      sketchArtifacts.putEntry(sketchArtifactKey(sessionId, saved.uri), {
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
