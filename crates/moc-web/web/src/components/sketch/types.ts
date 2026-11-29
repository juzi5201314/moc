// 轻量矢量画板数据模型：仅在前端内存流转，发送前可无损二次编辑，提交时栅格化导出 PNG。

export type SketchTool = "select" | "brush" | "text" | "shape" | "eraser";
export type BrushKind = "pen" | "highlighter";
export type ShapeKind = "rect" | "ellipse" | "arrow" | "line" | "callout";
export type FillMode = "none" | "translucent" | "solid";
export type StrokeStyle = "solid" | "dashed";
export type CanvasBackground = "white" | "grid" | "dark" | "transparent";
export type AspectPreset = "1:1" | "4:3" | "16:9" | "3:4" | "9:16";
export type SketchConfirmMode = "replace" | "append";

/** 画布逻辑坐标点：[x, y, pressure]，pressure 范围 0..1。 */
export type StrokePoint = [number, number, number];

export type Point = { x: number; y: number };
export type Bounds = { x: number; y: number; width: number; height: number };

type BaseElement = {
  id: string;
  /** 绕元素包围盒中心顺时针旋转的弧度。 */
  rotation: number;
  opacity: number;
};

export type FreehandElement = BaseElement & {
  kind: "stroke";
  brush: BrushKind;
  color: string;
  size: number;
  points: StrokePoint[];
};

export type BoxShapeElement = BaseElement & {
  kind: "box";
  shape: "rect" | "ellipse";
  x: number;
  y: number;
  width: number;
  height: number;
  color: string;
  strokeWidth: number;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
};

export type LineElement = BaseElement & {
  kind: "line";
  shape: "line" | "arrow";
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  color: string;
  strokeWidth: number;
  strokeStyle: StrokeStyle;
};

export type CalloutElement = BaseElement & {
  kind: "callout";
  /** 圆心坐标。 */
  x: number;
  y: number;
  radius: number;
  number: number;
  color: string;
};

export type TextElement = BaseElement & {
  kind: "text";
  /** 左上角坐标。 */
  x: number;
  y: number;
  text: string;
  color: string;
  fontSize: number;
  /** 是否在文字后绘制高对比度圆角底衬，便于在截图上清晰标注。 */
  pill: boolean;
};

export type ImageElement = BaseElement & {
  kind: "image";
  x: number;
  y: number;
  width: number;
  height: number;
  src: string;
  naturalWidth: number;
  naturalHeight: number;
};

export type SketchElement =
  | FreehandElement
  | BoxShapeElement
  | LineElement
  | CalloutElement
  | TextElement
  | ImageElement;

export type SketchBackgroundImage = {
  src: string;
  naturalWidth: number;
  naturalHeight: number;
  /** 顺时针旋转角度。 */
  rotate: 0 | 90 | 180 | 270;
};

export type SketchDocument = {
  version: 1;
  /** 逻辑画布像素尺寸（无底图时由比例预设决定，有底图时适配底图比例）。 */
  width: number;
  height: number;
  background: CanvasBackground;
  backgroundImage: SketchBackgroundImage | null;
  elements: SketchElement[];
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

/** 预设比例对应的逻辑画布尺寸。 */
export const ASPECT_DIMENSIONS: Record<AspectPreset, { width: number; height: number }> = {
  "1:1": { width: 1200, height: 1200 },
  "4:3": { width: 1440, height: 1080 },
  "16:9": { width: 1600, height: 900 },
  "3:4": { width: 1080, height: 1440 },
  "9:16": { width: 900, height: 1600 },
};

/** 13 个高辨识度预设色点（对齐 ChatGPT 草图调色盘的语义色谱）。 */
export const SKETCH_PALETTE = [
  "#111111", // 黑
  "#646872", // 灰
  "#7c3f12", // 棕
  "#c63a24", // 砖红
  "#df7820", // 橙
  "#eab308", // 明黄
  "#4c9a45", // 草绿
  "#3c8a79", // 青绿
  "#4ea3c4", // 天蓝
  "#3568e8", // 宝蓝
  "#4c49d9", // 靛蓝
  "#8338ec", // 紫
  "#c93772", // 玫红
] as const;

export const MAX_CANVAS_EDGE = 2048;
export const MIN_BACKGROUND_EDGE = 800;

export function createEmptyDocument(aspect: AspectPreset = "1:1"): SketchDocument {
  const { width, height } = ASPECT_DIMENSIONS[aspect];
  return {
    version: 1,
    width,
    height,
    background: "white",
    backgroundImage: null,
    elements: [],
  };
}

/** 按底图原始宽高与旋转角度推导逻辑画布尺寸：等比钳制在 [MIN_BACKGROUND_EDGE, MAX_CANVAS_EDGE]。 */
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
  if (maxEdge > MAX_CANVAS_EDGE) {
    scale = MAX_CANVAS_EDGE / maxEdge;
  } else if (maxEdge < MIN_BACKGROUND_EDGE) {
    scale = MIN_BACKGROUND_EDGE / maxEdge;
  }
  return {
    width: Math.max(1, Math.round(safeW * scale)),
    height: Math.max(1, Math.round(safeH * scale)),
  };
}

/** 计算下一个自增序号圆标数字。 */
export function nextCalloutNumber(elements: readonly SketchElement[]): number {
  let max = 0;
  for (const el of elements) {
    if (el.kind === "callout" && el.number > max) max = el.number;
  }
  return max + 1;
}

/** 浅克隆文档用于回传与跨次编辑隔离，避免外部意外突变数组。 */
export function cloneDocument(doc: SketchDocument): SketchDocument {
  return {
    ...doc,
    backgroundImage: doc.backgroundImage ? { ...doc.backgroundImage } : null,
    elements: doc.elements.map((el) =>
      el.kind === "stroke"
        ? { ...el, points: el.points.map((pt) => [pt[0], pt[1], pt[2]] as StrokePoint) }
        : { ...el },
    ),
  };
}
