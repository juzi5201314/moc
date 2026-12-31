// Excalidraw 懒加载运行时桥接：
// - 首次加载前配置同源 `window.EXCALIDRAW_ASSET_PATH = "/excalidraw-assets/"` 并把 CJK 回退族 `"Xiaolai"`
//   注册到 moc 内嵌 `Noto Sans SC`，零外链、零额外中文字体体积；
// - 统一提供 SVG 预览渲染（`skipInliningFonts: true` 零 WASM）、PNG 导出与独立 `.excalidraw` 导出。

import { NOTO_SANS_SC_FAMILY, NOTO_SANS_SC_URL } from "@/lib/fonts";
import { hydrateDocumentFiles } from "./image-files";
import { EXCALIDRAW_FONT_FAMILY, type SketchStylePreset, stylePresetDefaults } from "./theme";
import {
  CANVAS_FRAME_ID,
  hasBackgroundImageElement,
  hasExplicitBackgroundColor,
  isDarkHexColor,
  type SketchDocument,
  type SketchElement,
  type SketchFileEntry,
} from "./types";

type ExcalidrawModule = typeof import("@excalidraw/excalidraw");

let runtimePromise: Promise<ExcalidrawModule> | null = null;
let fontsRegistered = false;

declare global {
  interface Window {
    EXCALIDRAW_ASSET_PATH?: string | string[];
  }
}

/** 注册内嵌 Noto Sans SC 作为 Excalidraw 的中文回退字体（替代被裁剪的 12 MB Xiaolai）。 */
function ensureExcalidrawCjkFont(): void {
  if (fontsRegistered || typeof document === "undefined" || typeof FontFace === "undefined") {
    return;
  }
  fontsRegistered = true;
  const descriptors: FontFaceDescriptors = {
    style: "normal",
    weight: "100 900",
    display: "swap",
  };
  for (const family of ["Xiaolai", NOTO_SANS_SC_FAMILY]) {
    const already = [...document.fonts].some(
      (f) => f.family.replaceAll('"', "") === family && f.status !== "error",
    );
    if (already) continue;
    try {
      const face = new FontFace(family, `url("${NOTO_SANS_SC_URL}") format("woff2")`, descriptors);
      document.fonts.add(face);
    } catch {
      // 忽略受限环境或测试 jsdom 中的 FontFace 构造限制
    }
  }
}

/** 懒加载 `@excalidraw/excalidraw` 及其样式，保证未打开画板时不进入首屏主包。 */
export function loadExcalidraw(): Promise<ExcalidrawModule> {
  if (typeof window !== "undefined") {
    window.EXCALIDRAW_ASSET_PATH = "/excalidraw-assets/";
  }
  ensureExcalidrawCjkFont();
  if (!runtimePromise) {
    runtimePromise = Promise.all([
      import("@excalidraw/excalidraw"),
      import("@excalidraw/excalidraw/index.css"),
      import("./excalidraw-theme.css"),
    ]).then(([mod]) => mod);
  }
  return runtimePromise;
}

/** 将文档风格覆盖应用到元素副本（供对话卡片一键切换 Hand-drawn / Clean 预览）。 */
export function applyStylePresetToElements(
  elements: readonly SketchElement[],
  preset: SketchStylePreset | undefined,
): SketchElement[] {
  if (!preset) return elements as SketchElement[];
  const { roughness, fontFamily } = stylePresetDefaults(preset);
  return elements.map((el) => {
    if (el.isDeleted === true || el.type === "image" || el.type === "frame") return el;
    if (el.type === "text") {
      // 保留等宽代码体 Cascadia，仅在手绘/无衬线之间跟随预设切换
      const currentFont = el.fontFamily;
      const nextFont = currentFont === EXCALIDRAW_FONT_FAMILY.Cascadia ? currentFont : fontFamily;
      return { ...el, roughness, fontFamily: nextFont };
    }
    return { ...el, roughness };
  });
}

function toExcalidrawBinaryFiles(
  files: Record<string, SketchFileEntry> | undefined,
): Record<string, { id: string; mimeType: string; dataURL: string; created: number }> {
  const out: Record<string, { id: string; mimeType: string; dataURL: string; created: number }> =
    {};
  if (!files) return out;
  for (const [id, entry] of Object.entries(files)) {
    if (!entry?.dataURL) continue;
    out[id] = {
      id: entry.id || id,
      mimeType: entry.mimeType || "image/png",
      dataURL: entry.dataURL,
      created: entry.created ?? Date.now(),
    };
  }
  return out;
}

export type RenderExportOptions = {
  sessionId?: string | null;
  stylePreset?: SketchStylePreset;
  hostDark?: boolean;
  includeBackground?: boolean;
  exportPadding?: number;
  scale?: number;
};

/** 判定文档的固定画幅导出 frame（仅在无超框批注时作为裁切边界）。 */
function resolveExportingFrame(
  doc: SketchDocument,
  restoredElements: readonly Record<string, unknown>[],
): Record<string, unknown> | null {
  const frameId = doc.canvasFrameId;
  if (!frameId) return null;
  const frame = restoredElements.find(
    (el) =>
      el.isDeleted !== true &&
      el.type === "frame" &&
      (el.id === frameId || el.id === CANVAS_FRAME_ID),
  );
  return frame ?? null;
}

/**
 * 统一解析 Excalidraw 渲染/导出的明暗模式与背景色：
 * Excalidraw 暗色模式对整张 SVG 施加 `invert(93%) hue-rotate(180deg)`，因此传给 Excalidraw 的
 * `viewBackgroundColor` 必须处于浅色色域（如 `#ffffff` 经反转后成为 `#121212` 深色底），避免深色 hex 被反成白底。
 */
export function resolveRenderSurface(
  doc: Pick<SketchDocument, "elements" | "appState">,
  options?: Pick<RenderExportOptions, "hostDark" | "includeBackground">,
): { dark: boolean; includeBg: boolean; viewBg: string; hasBg: boolean } {
  const hasBg = hasBackgroundImageElement(doc);
  const rawBg = doc.appState?.viewBackgroundColor?.trim();
  const explicitBg = hasExplicitBackgroundColor(doc);
  if (hasBg) {
    return {
      dark: false,
      includeBg: options?.includeBackground ?? true,
      viewBg: "#ffffff",
      hasBg: true,
    };
  }
  if (explicitBg && rawBg) {
    if (isDarkHexColor(rawBg)) {
      return {
        dark: true,
        includeBg: options?.includeBackground ?? true,
        viewBg: "#ffffff",
        hasBg: false,
      };
    }
    return {
      dark: false,
      includeBg: options?.includeBackground ?? true,
      viewBg: rawBg,
      hasBg: false,
    };
  }
  return {
    dark: Boolean(options?.hostDark),
    includeBg: options?.includeBackground ?? false,
    viewBg: "#ffffff",
    hasBg: false,
  };
}

/** 渲染文档为内联纯矢量 SVG 字符串（跳过 WASM 字体子集化，严格满足零 WASM CSP）。 */
export async function renderDocumentToSvg(
  doc: SketchDocument,
  options?: RenderExportOptions,
): Promise<{ svg: string; width: number; height: number }> {
  const mod = await loadExcalidraw();
  const { document: hydrated } = await hydrateDocumentFiles(doc, options?.sessionId);
  const styled = applyStylePresetToElements(hydrated.elements, options?.stylePreset);
  const restored = mod.restoreElements(styled as never, null);
  const active = restored.filter((el) => !el.isDeleted);
  const { dark, includeBg, viewBg, hasBg } = resolveRenderSurface(hydrated, options);
  const exportingFrame = resolveExportingFrame(
    hydrated,
    active as unknown as Record<string, unknown>[],
  );

  const svgEl = await mod.exportToSvg({
    elements: active,
    appState: {
      exportBackground: includeBg,
      viewBackgroundColor: viewBg,
      exportWithDarkMode: dark,
    },
    files: toExcalidrawBinaryFiles(hydrated.files) as never,
    exportPadding: options?.exportPadding ?? (hasBg ? 0 : 20),
    exportingFrame: (exportingFrame as never) ?? null,
    skipInliningFonts: true,
  });

  const vb = svgEl.getAttribute("viewBox")?.trim().split(/\s+/).map(Number);
  const width =
    (vb && vb.length === 4 && Number.isFinite(vb[2]) && vb[2] > 0
      ? Math.ceil(vb[2])
      : Number.parseFloat(svgEl.getAttribute("width") ?? "800")) || 800;
  const height =
    (vb && vb.length === 4 && Number.isFinite(vb[3]) && vb[3] > 0
      ? Math.ceil(vb[3])
      : Number.parseFloat(svgEl.getAttribute("height") ?? "600")) || 600;

  return {
    svg: new XMLSerializer().serializeToString(svgEl),
    width: Math.max(1, Math.round(width)),
    height: Math.max(1, Math.round(height)),
  };
}

/** 将文档渲染导出为 PNG Blob / Data URL / 纯 Base64（自动限制超大画布边长防内存溢出）。 */
export async function exportDocumentToPng(
  doc: SketchDocument,
  options?: RenderExportOptions,
): Promise<{ blob: Blob; dataUrl: string; base64: string }> {
  const mod = await loadExcalidraw();
  const { document: hydrated } = await hydrateDocumentFiles(doc, options?.sessionId);
  const styled = applyStylePresetToElements(hydrated.elements, options?.stylePreset);
  const restored = mod.restoreElements(styled as never, null);
  const active = restored.filter((el) => !el.isDeleted);
  const { dark, includeBg, viewBg, hasBg } = resolveRenderSurface(hydrated, {
    ...options,
    includeBackground: options?.includeBackground ?? true,
  });
  const exportingFrame = resolveExportingFrame(
    hydrated,
    active as unknown as Record<string, unknown>[],
  );

  const blob = await mod.exportToBlob({
    elements: active,
    appState: {
      exportBackground: includeBg,
      viewBackgroundColor: viewBg,
      exportWithDarkMode: dark,
      exportScale: options?.scale ?? 2,
    },
    files: toExcalidrawBinaryFiles(hydrated.files) as never,
    mimeType: "image/png",
    exportPadding: options?.exportPadding ?? (hasBg || exportingFrame ? 0 : 20),
    exportingFrame: (exportingFrame as never) ?? null,
    maxWidthOrHeight: 4096,
  });

  const dataUrl = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () =>
      typeof reader.result === "string" ? resolve(reader.result) : reject(new Error("Read failed"));
    reader.onerror = () => reject(reader.error ?? new Error("Read failed"));
    reader.readAsDataURL(blob);
  });
  const prefix = "data:image/png;base64,";
  const base64 = dataUrl.startsWith(prefix) ? dataUrl.slice(prefix.length) : dataUrl;
  return { blob, dataUrl, base64 };
}

/** 导出独立 `.excalidraw` v2 JSON（补全全部外置图片 `dataURL`，可直接拖入 excalidraw.com 离线打开）。 */
export async function exportDocumentToFullExcalidrawJson(
  doc: SketchDocument,
  options?: { sessionId?: string | null; stylePreset?: SketchStylePreset },
): Promise<string> {
  const mod = await loadExcalidraw();
  const { document: hydrated } = await hydrateDocumentFiles(doc, options?.sessionId);
  const styled = applyStylePresetToElements(hydrated.elements, options?.stylePreset);
  const restored = mod.restoreElements(styled as never, null).filter((el) => !el.isDeleted);
  const files = toExcalidrawBinaryFiles(hydrated.files);
  return mod.serializeAsJSON(
    restored,
    {
      viewBackgroundColor: hydrated.appState?.viewBackgroundColor ?? "#ffffff",
      gridSize: hydrated.appState?.gridSize ?? undefined,
    },
    files as never,
    "local",
  );
}
