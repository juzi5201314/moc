// 画板预览使用 dataURL，保存到会话时改用文件引用。

import { nanoid } from "nanoid";
import { resolveAnchorTarget } from "@/lib/file-target";
import { resolvePersistentImageSrc } from "@/lib/image-attachments";
import type { ResourceInspectResult } from "@/protocol/types";
import type { SketchStylePreset } from "./theme";
import {
  BACKGROUND_IMAGE_ELEMENT_ID,
  fitBackgroundCanvasSize,
  type SketchDocument,
  type SketchElement,
  type SketchFileEntry,
} from "./types";

const INLINE_URL_RE = /^(?:data:|blob:)/i;
/** 会话内用户上传图片的编号引用（如 `#1`、`#2`），按会话消息顺序从 1 递增。 */
const USER_IMAGE_REF_RE = /^#([1-9]\d*)$/;
const MIME_EXT: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/jpg": "jpg",
  "image/webp": "webp",
  "image/gif": "gif",
  "image/svg+xml": "svg",
  "image/avif": "avif",
};

export type ResolvedImageAsset = {
  dataURL: string;
  mimeType: string;
  naturalWidth: number;
  naturalHeight: number;
  /** 若来源本身对应持久化路径/URI，原样保留供版本保存复用。 */
  persistentRef?: string;
};

/** 预览和编辑共用缓存，避免重复下载和编码同一张图片。 */
const IMAGE_CACHE_LIMIT = 64;
const resolvedImageCache = new Map<string, ResolvedImageAsset>();

function readCache(key: string): ResolvedImageAsset | undefined {
  const hit = resolvedImageCache.get(key);
  if (hit) {
    resolvedImageCache.delete(key);
    resolvedImageCache.set(key, hit);
  }
  return hit;
}

function writeCache(key: string, value: ResolvedImageAsset): void {
  if (resolvedImageCache.has(key)) resolvedImageCache.delete(key);
  resolvedImageCache.set(key, value);
  if (resolvedImageCache.size > IMAGE_CACHE_LIMIT) {
    const oldest = resolvedImageCache.keys().next().value;
    if (oldest !== undefined) resolvedImageCache.delete(oldest);
  }
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () =>
      typeof reader.result === "string"
        ? resolve(reader.result)
        : reject(reader.error ?? new Error("Failed to read image blob"));
    reader.onerror = () => reject(reader.error ?? new Error("Failed to read image blob"));
    reader.readAsDataURL(blob);
  });
}

function parseDataUrlMime(dataUrl: string): string {
  const m = /^data:([^;,]+)/i.exec(dataUrl);
  return m?.[1]?.toLowerCase() || "image/png";
}

function dataUrlToBlob(dataUrl: string, fallbackMime = "image/png"): Blob {
  const match = /^data:([^;,]+)?(;base64)?,(.*)$/s.exec(dataUrl);
  if (!match) throw new Error("Invalid data URL");
  const mime = match[1] || fallbackMime;
  const isBase64 = Boolean(match[2]);
  const payload = match[3] ?? "";
  if (!isBase64) {
    return new Blob([decodeURIComponent(payload)], { type: mime });
  }
  const binary = atob(payload);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return new Blob([bytes], { type: mime });
}

function measureImageDimensions(
  src: string,
): Promise<{ naturalWidth: number; naturalHeight: number }> {
  if (typeof Image === "undefined") {
    return Promise.resolve({ naturalWidth: 1200, naturalHeight: 800 });
  }
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.crossOrigin = "anonymous";
    img.onload = () =>
      resolve({
        naturalWidth: img.naturalWidth || 1200,
        naturalHeight: img.naturalHeight || 800,
      });
    img.onerror = () => reject(new Error("Failed to decode image"));
    img.src = src;
  });
}

/** 只保存原始路径，去掉 /fs/raw 的临时令牌。 */
export function extractPersistentRefFromUrl(src: string): string | undefined {
  const trimmed = src.trim();
  if (!trimmed || INLINE_URL_RE.test(trimmed) || USER_IMAGE_REF_RE.test(trimmed)) return undefined;
  if (trimmed.startsWith("/fs/raw")) {
    try {
      const parsed = new URL(trimmed, "http://127.0.0.1");
      const rawPath = parsed.searchParams.get("path")?.trim();
      return rawPath || undefined;
    } catch {
      return undefined;
    }
  }
  // 局部路由（如 /image-playground/api/）只在当前页面可用，保存时需上传图片。
  if (trimmed.startsWith("/")) return undefined;
  return trimmed;
}

/** 解析图片引用，读取图片数据和尺寸。 */
export async function resolveImageRefToDataUrl(
  rawRef: string,
  sessionId?: string | null,
): Promise<ResolvedImageAsset | null> {
  const ref = rawRef.trim();
  if (!ref) return null;

  const userImgMatch = USER_IMAGE_REF_RE.exec(ref);
  if (userImgMatch) {
    if (!sessionId || sessionId === "draft-session") return null;
    const imgNum = Number.parseInt(userImgMatch[1], 10);
    const [{ useTranscript }, { imageDataUrl }] = await Promise.all([
      import("@/store/transcript"),
      import("@/lib/image-attachments"),
    ]);
    const entry = useTranscript.getState().bySession[sessionId]?.userImages?.[imgNum];
    if (!entry?.source) return null;
    const resolvedSrc = imageDataUrl(entry.source);
    const asset = await resolveImageRefToDataUrl(resolvedSrc, sessionId);
    if (!asset) return null;
    // #N 只在当前会话中有效。省略 ref，让保存操作上传图片。
    return {
      dataURL: asset.dataURL,
      mimeType: asset.mimeType,
      naturalWidth: asset.naturalWidth,
      naturalHeight: asset.naturalHeight,
    };
  }

  // 1. 内存 Blob URL 优先还原已缓存的 data: 原文
  const persistentSrc = ref.startsWith("blob:") ? resolvePersistentImageSrc(ref) : ref;
  if (persistentSrc.startsWith("data:")) {
    const mimeType = parseDataUrlMime(persistentSrc);
    try {
      const { naturalWidth, naturalHeight } = await measureImageDimensions(persistentSrc);
      return { dataURL: persistentSrc, mimeType, naturalWidth, naturalHeight };
    } catch {
      return null;
    }
  }

  const cacheKey = `${sessionId ?? ""}|${persistentSrc}`;
  const cached = readCache(cacheKey);
  if (cached) return cached;

  let fetchUrl: string | null = null;
  let persistentRef = extractPersistentRefFromUrl(persistentSrc);

  if (/^(?:blob:|https?:\/\/|\/)/i.test(persistentSrc)) {
    fetchUrl = persistentSrc;
  } else {
    const [{ useTranscript }, { rawFileUrl }] = await Promise.all([
      import("@/store/transcript"),
      import("@/lib/web-api"),
    ]);
    const cwd = sessionId ? (useTranscript.getState().bySession[sessionId]?.info.cwd ?? "") : "";
    const parsed = resolveAnchorTarget(persistentSrc, cwd);
    if (parsed?.target.kind === "fs") {
      fetchUrl = rawFileUrl(parsed.target.path);
      persistentRef = persistentSrc;
    } else if (parsed?.target.kind === "resource") {
      if (!sessionId || sessionId === "draft-session") return null;
      try {
        const { rpc } = await import("@/protocol/client");
        const result = await rpc.call<ResourceInspectResult>("resource/inspect", {
          session_id: sessionId,
          refs: [parsed.target.uri],
        });
        const info = result.refs[0];
        if (
          info?.detail &&
          (info.kind === "artifact" || info.kind === "local" || info.kind === "skill")
        ) {
          fetchUrl = rawFileUrl(info.detail);
          persistentRef = parsed.target.uri;
        }
      } catch {
        return null;
      }
    }
  }

  if (!fetchUrl) return null;
  try {
    const response = await fetch(fetchUrl);
    if (!response.ok) return null;
    const blob = await response.blob();
    const dataURL = await blobToDataUrl(blob);
    const mimeType = blob.type || parseDataUrlMime(dataURL);
    const { naturalWidth, naturalHeight } = await measureImageDimensions(dataURL);
    const asset: ResolvedImageAsset = {
      dataURL,
      mimeType,
      naturalWidth,
      naturalHeight,
      persistentRef,
    };
    writeCache(cacheKey, asset);
    return asset;
  } catch {
    return null;
  }
}

/** 预览、编辑和导出 .excalidraw 时，将文件引用解析为 dataURL。 */
export async function hydrateDocumentFiles(
  doc: SketchDocument,
  sessionId?: string | null,
): Promise<{ document: SketchDocument; warning?: string }> {
  const files = doc.files;
  if (!files || Object.keys(files).length === 0) {
    return { document: doc };
  }

  const missing: string[] = [];
  let changed = false;
  const nextFiles: Record<string, SketchFileEntry> = { ...files };

  await Promise.all(
    Object.entries(files).map(async ([fileId, entry]) => {
      if (!entry) return;
      if (entry.dataURL && !entry.dataURL.startsWith("blob:")) return;
      const source = entry.ref || entry.dataURL;
      if (!source) return;
      const resolved = await resolveImageRefToDataUrl(source, sessionId);
      if (resolved) {
        nextFiles[fileId] = {
          ...entry,
          id: entry.id || fileId,
          mimeType: entry.mimeType || resolved.mimeType,
          dataURL: resolved.dataURL,
          ref: entry.ref ?? resolved.persistentRef,
          created: entry.created ?? Date.now(),
        };
        changed = true;
      } else {
        missing.push(entry.ref ?? fileId);
      }
    }),
  );

  return {
    document: changed ? { ...doc, files: nextFiles } : doc,
    warning:
      missing.length > 0 ? `Failed to load embedded image(s): ${missing.join(", ")}` : undefined,
  };
}

/** 只保存仍被引用的图片。复用已有路径，将内联图片和 #N 引用上传到会话目录。 */
export async function externalizeDocumentFiles(
  doc: SketchDocument,
  sessionId?: string | null,
  uploader?: (
    sid: string,
    file: Blob & { name?: string },
  ) => Promise<{ path: string; size: number }>,
): Promise<SketchDocument> {
  const usedFileIds = new Set<string>();
  for (const el of doc.elements) {
    if (el && el.isDeleted !== true && el.type === "image" && typeof el.fileId === "string") {
      usedFileIds.add(el.fileId);
    }
  }
  if (usedFileIds.size === 0 || !doc.files) {
    return doc.files && Object.keys(doc.files).length > 0 ? { ...doc, files: {} } : doc;
  }

  const realSession = sessionId && sessionId !== "draft-session" ? sessionId : null;
  const uploadFn =
    uploader ?? (realSession ? (await import("@/lib/web-api")).uploadSessionFile : undefined);
  const nextFiles: Record<string, SketchFileEntry> = {};

  await Promise.all(
    [...usedFileIds].map(async (fileId) => {
      const entry = doc.files?.[fileId];
      if (!entry) return;

      if (entry.ref && !INLINE_URL_RE.test(entry.ref) && !USER_IMAGE_REF_RE.test(entry.ref)) {
        nextFiles[fileId] = {
          id: entry.id || fileId,
          mimeType: entry.mimeType || "image/png",
          ref: entry.ref,
        };
        return;
      }

      if (!entry.dataURL) return;

      if (realSession && uploadFn) {
        let blob: Blob;
        let mime = entry.mimeType || "image/png";
        if (entry.dataURL.startsWith("data:")) {
          mime = parseDataUrlMime(entry.dataURL);
          blob = dataUrlToBlob(entry.dataURL, mime);
        } else {
          const resp = await fetch(entry.dataURL);
          if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
          blob = await resp.blob();
          mime = blob.type || mime;
        }
        const ext = MIME_EXT[mime] ?? "png";
        const named = Object.assign(blob, { name: `sketch-${fileId.slice(0, 12)}.${ext}` });
        const uploaded = await uploadFn(realSession, named);
        nextFiles[fileId] = {
          id: entry.id || fileId,
          mimeType: mime,
          ref: uploaded.path,
        };
        return;
      }

      // 草稿还没有可上传的会话目录，先保留 dataURL。
      nextFiles[fileId] = {
        id: entry.id || fileId,
        mimeType: entry.mimeType || "image/png",
        dataURL: entry.dataURL,
      };
    }),
  );

  return { ...doc, files: nextFiles };
}

/** 锁定底图，防止标注时误移图片。 */
export async function createBackgroundImageDocument(
  src: string,
  options?: {
    sessionId?: string | null;
    title?: string;
    style?: SketchStylePreset;
  },
): Promise<{ document: SketchDocument; width: number; height: number }> {
  const resolved = await resolveImageRefToDataUrl(src, options?.sessionId);
  if (!resolved) {
    throw new Error(`Failed to load background image: ${src}`);
  }
  const { width, height } = fitBackgroundCanvasSize(resolved.naturalWidth, resolved.naturalHeight);
  const fileId = `bg-${nanoid(10)}`;
  const now = Date.now();
  const bgEl: SketchElement = {
    id: BACKGROUND_IMAGE_ELEMENT_ID,
    type: "image",
    x: 0,
    y: 0,
    width,
    height,
    angle: 0,
    strokeColor: "transparent",
    backgroundColor: "transparent",
    fillStyle: "solid",
    strokeWidth: 2,
    strokeStyle: "solid",
    roughness: 0,
    opacity: 100,
    groupIds: [],
    frameId: null,
    roundness: null,
    seed: 1,
    version: 1,
    versionNonce: 1,
    isDeleted: false,
    boundElements: null,
    updated: now,
    link: null,
    locked: true,
    fileId,
    status: "saved",
    scale: [1, 1],
    crop: null,
    customData: { mocRole: "background" },
  };
  return {
    width,
    height,
    document: {
      type: "excalidraw",
      version: 2,
      source: "moc-sketch",
      ...(options?.title ? { title: options.title } : {}),
      ...(options?.style ? { style: options.style } : {}),
      elements: [bgEl],
      appState: {
        viewBackgroundColor: "#ffffff",
        gridSize: null,
      },
      files: {
        [fileId]: {
          id: fileId,
          mimeType: resolved.mimeType,
          dataURL: resolved.dataURL,
          ...(resolved.persistentRef ? { ref: resolved.persistentRef } : {}),
          created: now,
        },
      },
    },
  };
}
