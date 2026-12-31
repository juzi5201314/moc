// 矢量画板数据模型：基于标准 Excalidraw v2 结构，兼容紧凑版本持久化、外置图片引用与全量内存编辑态。

import type { SketchStylePreset } from "./theme";

export type { SketchStylePreset, SketchTone } from "./theme";

export type CanvasMode = "infinite" | "fixed";
export type AspectPreset = "1:1" | "4:3" | "16:9" | "3:4" | "9:16";
export type SketchConfirmMode = "replace" | "append";

export type Point = { x: number; y: number };
export type Bounds = { x: number; y: number; width: number; height: number };

/** 画板元素通用结构（与 ExcalidrawElement 对齐，保持零运行时依赖以支持首屏隔离与纯 Node 测试）。 */
export type SketchElement = Record<string, unknown> & {
  id: string;
  type: string;
  x?: number;
  y?: number;
  width?: number;
  height?: number;
  isDeleted?: boolean;
  fileId?: string | null;
  customData?: Record<string, unknown>;
};

/**
 * 画板图片资产条目：
 * - 内存中编辑与预览时持有 `dataURL`（供 Excalidraw 渲染）；
 * - 持久化到 `artifact://sketches/*.json` 时优先仅保存 `ref`（会话上传路径、`artifact://` URI 或工作区路径），
 *   避免 Base64 膨胀污染模型上下文，加载时自动还原。
 */
export type SketchFileEntry = {
  id: string;
  mimeType: string;
  dataURL?: string;
  /** 持久化资源引用（`artifact://...`、工作区路径或会话 `/uploads` 落盘路径）。 */
  ref?: string;
  created?: number;
};

export type SketchAppState = {
  viewBackgroundColor?: string;
  gridSize?: number | null;
};

/**
 * 统一矢量画板文档（标准 Excalidraw v2 JSON 超集）。
 * 顶层可选 `title`、`style` 与 `canvasFrameId` 供 moc 会话工件标题、两档风格切换与固定比例画幅导出使用。
 */
export type SketchDocument = {
  type: "excalidraw";
  version: 2;
  source?: string;
  /** 可选自然语言标题（同步用于会话工件列表、卡片眉标与版本命名）。 */
  title?: string;
  /** 可选单图覆盖风格预设；省略时跟随用户全局 `sketchStyle`（默认 hand-drawn）。 */
  style?: SketchStylePreset;
  /** 可选固定画幅 frame ID（Image Playground 固定比例画布导出边界）。 */
  canvasFrameId?: string;
  elements: SketchElement[];
  appState?: SketchAppState;
  files?: Record<string, SketchFileEntry>;
};

export type SketchResult = {
  file: File;
  dataUrl: string;
  /** 不含 `data:image/png;base64,` 前缀的纯 Base64 字符串。 */
  base64: string;
  mediaType: "image/png";
  document: SketchDocument;
  mode: SketchConfirmMode;
};

/** 预设比例对应的逻辑画布尺寸（Image Playground 固定画幅 frame 使用）。 */
export const ASPECT_DIMENSIONS: Record<AspectPreset, { width: number; height: number }> = {
  "1:1": { width: 1024, height: 1024 },
  "4:3": { width: 1200, height: 900 },
  "16:9": { width: 1440, height: 810 },
  "3:4": { width: 900, height: 1200 },
  "9:16": { width: 810, height: 1440 },
};

export const CANVAS_FRAME_ID = "moc-canvas-frame";
export const BACKGROUND_IMAGE_ELEMENT_ID = "moc-bg-image";
export const MAX_BACKGROUND_EDGE = 1920;
export const MIN_BACKGROUND_EDGE = 640;

/** 构造固定画幅用的 Excalidraw frame 元素。 */
export function createCanvasFrameElement(aspect: AspectPreset): SketchElement {
  const { width, height } = ASPECT_DIMENSIONS[aspect];
  return {
    id: CANVAS_FRAME_ID,
    type: "frame",
    x: 0,
    y: 0,
    width,
    height,
    angle: 0,
    strokeColor: "#bbb",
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
    updated: Date.now(),
    link: null,
    locked: true,
    name: `Canvas (${aspect})`,
    customData: { mocRole: "canvas-frame", aspect },
  };
}

export function createEmptyDocument(
  aspect: AspectPreset = "1:1",
  canvasMode: CanvasMode = "infinite",
  style?: SketchStylePreset,
): SketchDocument {
  const elements = canvasMode === "fixed" ? [createCanvasFrameElement(aspect)] : [];
  return {
    type: "excalidraw",
    version: 2,
    source: "moc-sketch",
    ...(style ? { style } : {}),
    ...(canvasMode === "fixed" ? { canvasFrameId: CANVAS_FRAME_ID } : {}),
    elements,
    appState: {
      viewBackgroundColor: canvasMode === "fixed" ? "#ffffff" : "transparent",
      gridSize: null,
    },
    files: {},
  };
}

/** 按底图原始宽高推导画布内逻辑尺寸：等比钳制在 [MIN_BACKGROUND_EDGE, MAX_BACKGROUND_EDGE]。 */
export function fitBackgroundCanvasSize(
  naturalWidth: number,
  naturalHeight: number,
  rotate: 0 | 90 | 180 | 270 = 0,
): { width: number; height: number } {
  const rawW = rotate === 90 || rotate === 270 ? naturalHeight : naturalWidth;
  const rawH = rotate === 90 || rotate === 270 ? naturalWidth : naturalHeight;
  const safeW = Math.max(1, rawW);
  const safeH = Math.max(1, rawH);
  const maxEdge = Math.max(safeW, safeH);
  let scale = 1;
  if (maxEdge > MAX_BACKGROUND_EDGE) {
    scale = MAX_BACKGROUND_EDGE / maxEdge;
  } else if (maxEdge < MIN_BACKGROUND_EDGE) {
    scale = MIN_BACKGROUND_EDGE / maxEdge;
  }
  return {
    width: Math.max(1, Math.round(safeW * scale)),
    height: Math.max(1, Math.round(safeH * scale)),
  };
}

/** 返回未标记删除的存活元素列表。 */
export function getActiveElements(doc: Pick<SketchDocument, "elements">): SketchElement[] {
  return doc.elements.filter((el) => el && el.isDeleted !== true);
}

/** 判断文档是否包含底图或嵌入式位图（底图标注默认使用浅色画布避免反色偏色）。 */
export function hasDocumentImages(doc: Pick<SketchDocument, "elements">): boolean {
  return doc.elements.some((el) => el && el.isDeleted !== true && el.type === "image");
}

/** 判断文档是否包含标注底图元素（区别于纯矢量图）。 */
export function hasBackgroundImageElement(doc: Pick<SketchDocument, "elements">): boolean {
  return doc.elements.some(
    (el) =>
      el &&
      el.isDeleted !== true &&
      el.type === "image" &&
      (el.id === BACKGROUND_IMAGE_ELEMENT_ID || el.customData?.mocRole === "background"),
  );
}

/** 判断文档是否显式声明了非透明画布底色（如 `background: "white" | "dark"` 或自定义色值）。 */
export function hasExplicitBackgroundColor(doc: Pick<SketchDocument, "appState">): boolean {
  const bg = doc.appState?.viewBackgroundColor?.trim().toLowerCase();
  return Boolean(bg && bg !== "transparent");
}

/** 判断十六进制背景色是否为深色（用于协调 Excalidraw 滤镜反转逻辑，避免深底被反成白底）。 */
export function isDarkHexColor(raw: string | undefined): boolean {
  if (!raw) return false;
  const hex = raw.trim().replace(/^#/, "");
  let r: number;
  let g: number;
  let b: number;
  if (hex.length === 3 && /^[0-9a-f]{3}$/i.test(hex)) {
    r = Number.parseInt(hex[0] + hex[0], 16);
    g = Number.parseInt(hex[1] + hex[1], 16);
    b = Number.parseInt(hex[2] + hex[2], 16);
  } else if ((hex.length === 6 || hex.length === 8) && /^[0-9a-f]+$/i.test(hex)) {
    r = Number.parseInt(hex.slice(0, 2), 16);
    g = Number.parseInt(hex.slice(2, 4), 16);
    b = Number.parseInt(hex.slice(4, 6), 16);
  } else {
    return false;
  }
  const luminance = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
  return luminance < 0.35;
}

/** 判断文档是否包含可绘制/可提交的实质内容（忽略空固定画幅框本身）。 */
export function hasDrawableContent(doc: Pick<SketchDocument, "elements">): boolean {
  return doc.elements.some(
    (el) =>
      el &&
      el.isDeleted !== true &&
      !(
        el.type === "frame" &&
        (el.id === CANVAS_FRAME_ID || el.customData?.mocRole === "canvas-frame")
      ),
  );
}

/** 判定对象是否为新版 Excalidraw v2 SketchDocument。 */
export function isSketchDocument(value: unknown): value is SketchDocument {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const obj = value as Record<string, unknown>;
  return obj.type === "excalidraw" && Array.isArray(obj.elements);
}

/** 深克隆整份文档，避免外部状态突变。 */
export function cloneDocument(doc: SketchDocument): SketchDocument {
  return structuredClone(doc);
}
