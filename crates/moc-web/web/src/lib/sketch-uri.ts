// 会话级矢量画板 URI（`artifact://sketches/<name>.json`）白名单校验、不可变版本命名与自动持久化判断工具。

import type { SketchDocument } from "@/components/sketch/types";

const SKETCH_URI_RE = /^artifact:\/\/sketches\/[A-Za-z0-9][A-Za-z0-9._-]{0,122}\.json$/;

/** 与 moc-core `is_valid_sketch_filename` 一致：单段安全 ASCII 文件名、禁 `..`、强制 `.json`。 */
export function isSketchArtifactUri(uri: string): boolean {
  return SKETCH_URI_RE.test(uri) && !uri.includes("..");
}

/** 将用户或标题转为合法 ASCII stem（不含 `.json`）。 */
export function slugifySketchName(raw: string | undefined, fallback = "sketch"): string {
  const base = (raw ?? "")
    .trim()
    .replace(/\.[^.]+$/, "")
    .replace(/[^A-Za-z0-9_-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[^A-Za-z0-9]+|-+$/g, "")
    .slice(0, 64)
    .toLowerCase();
  return base || fallback;
}

/** 拆解 `artifact://sketches/<base>-v<N>.json` 或 `<base>.json` 的版本基名与当前版本号。 */
export function parseSketchVersionUri(uri: string): { base: string; version: number } | null {
  if (!isSketchArtifactUri(uri)) return null;
  const filename = uri.slice("artifact://sketches/".length);
  const stem = filename.slice(0, -".json".length);
  const match = /^(.*?)(?:-v(\d+))$/i.exec(stem);
  if (match?.[1]) {
    const version = Number.parseInt(match[2], 10);
    if (Number.isFinite(version) && version >= 1) {
      return { base: match[1], version };
    }
  }
  return { base: stem, version: 1 };
}

/**
 * 推导下一版本的画板 URI，避免覆盖已有历史版本：
 * - 若有来源 `baseUri`（如 `auth-flow-v2.json`），从 `existingUris` 中取同基名最大版本号 + 1；
 * - 若无来源 URI（新建或基于内联画板分叉），按标题生成 `<slug>-v1.json` / `<slug>-v2.json`。
 */
export function allocateNextSketchUri(
  options: {
    baseUri?: string;
    title?: string;
    defaultBase?: string;
  },
  existingUris: Iterable<string>,
): string {
  const existing = new Set(existingUris);
  const parsed = options.baseUri ? parseSketchVersionUri(options.baseUri) : null;
  const base = parsed
    ? parsed.base
    : slugifySketchName(options.title, options.defaultBase ?? "sketch");

  // 统计同一基名在当前会话中已占用的最高版本号
  let maxVer = parsed ? parsed.version : 0;
  for (const uri of existing) {
    const item = parseSketchVersionUri(uri);
    if (item && item.base.toLowerCase() === base.toLowerCase()) {
      if (item.version > maxVer) maxVer = item.version;
    }
  }
  let nextVer = maxVer + 1;
  while (true) {
    const candidate = `artifact://sketches/${base}-v${nextVer}.json`;
    if (!existing.has(candidate)) return candidate;
    nextVer++;
  }
}

/** 从 URI 提取可读文件名。 */
export function sketchTitleFromUri(uri: string): string {
  return uri.slice("artifact://sketches/".length);
}

/**
 * 判断画板确认时是否自动保存为不可变会话画板 `artifact://sketches/<base>-vN.json`：
 * - 无矢量元素时无结构可存；
 * - 已有 `sourceUri` 的协作画板始终保存新版本；
 * - 带内联 `data:` 底图的标注在序列化时会丢弃底图，自动保存只会留下悬空标注，
 *   仅在前端内存 `image.sketch` 保留以便发送前继续编辑。
 */
export function shouldAutoPersistSketch(
  doc: Pick<SketchDocument, "elements" | "backgroundImage">,
  sourceUri?: string,
): boolean {
  if (doc.elements.length === 0) return false;
  if (sourceUri) return true;
  if (doc.backgroundImage?.src.startsWith("data:")) return false;
  return true;
}
