// 矢量画板数据模型：支持前端画板交互、Agent 声明式渲染、会话版本持久化与 PNG/SVG/.excalidraw 导出。

import type { SketchStylePreset, SketchTone } from "./theme";

export type { SketchStylePreset, SketchTone };

export type CanvasMode = "infinite" | "fixed";

export type SketchTool =
  | "hand"
  | "select"
  | "rect"
  | "ellipse"
  | "diamond"
  | "cylinder"
  | "frame"
  | "arrow"
  | "line"
  | "brush"
  | "text"
  | "callout"
  | "eraser"
  | "redact"
  | "spotlight"
  | "fill"
  | "draw2shape";

export type BrushKind = "pen" | "highlighter";
export type BoxShapeKind = "rect" | "ellipse" | "diamond" | "cylinder" | "pill";
export type ShapeKind =
  | "rect"
  | "ellipse"
  | "diamond"
  | "cylinder"
  | "frame"
  | "arrow"
  | "line"
  | "callout";
export type FillMode = "none" | "translucent" | "solid" | "hachure" | "cross-hatch";
export type StrokeStyle = "solid" | "dashed" | "dotted";
export type CornerStyle = "round" | "sharp";
export type ArrowType = "sharp" | "curved" | "elbow";
export type Arrowhead =
  | "none"
  | "arrow"
  | "triangle"
  | "triangle-outline"
  | "circle"
  | "circle-outline"
  | "diamond"
  | "bar";
export type FontFamily = "sans" | "hand" | "mono";
export type TextAlign = "left" | "center" | "right";
export type EraserMode = "object" | "partial";
export type RedactMode = "pixelate" | "blur";
export type SelectionMode = "overlap" | "wrap";
export type WheelMode = "auto" | "zoom" | "pan";
export type CanvasBackground = "auto" | "white" | "grid" | "dark" | "transparent";
export type AspectPreset = "1:1" | "4:3" | "16:9" | "3:4" | "9:16";
export type SketchConfirmMode = "replace" | "append";
export type ExportArea = "auto" | "paper" | "background-only" | "selection";

/** 画布逻辑坐标点：[x, y, pressure]，pressure 范围 0..1。 */
export type StrokePoint = [number, number, number];

export type Point = { x: number; y: number };
export type Bounds = { x: number; y: number; width: number; height: number };

/** 图形内嵌文字属性（与容器原子共存，移动/缩放/复制/删除零脱节）。 */
export type BoundText = {
  text: string;
  color?: string;
  fontSize?: number;
  fontFamily?: FontFamily;
  align?: TextAlign;
};

/** 箭头/直线绑定关系：记录目标元素 ID 与目标局部归一化锚点（范围 [-1, 1]）。 */
export type LineBinding = {
  elementId: string;
  /** 目标局部坐标系下的相对锚点（x,y ∈ [-1, 1]，(0,0) 表示按方向自动求边缘交点）。 */
  anchor: Point;
  /** 端点到目标边缘的呼吸间距（画布像素）。 */
  gap: number;
};

/** 裁剪矩形（图片自然像素坐标系下）。 */
export type ImageCrop = {
  x: number;
  y: number;
  width: number;
  height: number;
};

type BaseElement = {
  id: string;
  /** 绕元素包围盒中心顺时针旋转的弧度。 */
  rotation: number;
  /** 不透明度（0..1）。 */
  opacity: number;
  /** 是否锁定（锁定后禁止拖动、编辑和擦除）。 */
  locked?: boolean;
  /** 所属编组 ID 列表，由内层到外层排列（与 Excalidraw 约定一致）。 */
  groupIds?: string[];
  /** 可选语义调色板（浅/深主题自动映射，未设置时使用元素显式颜色）。 */
  tone?: SketchTone;
  /** 确定性手绘随机种子（缺省按元素 id 稳定派生）。 */
  seed?: number;
};

export type FreehandElement = BaseElement & {
  kind: "stroke";
  brush: BrushKind;
  color: string;
  size: number;
  points: StrokePoint[];
  /** 可选油漆桶填充色（闭合或半闭合手绘笔迹）。 */
  fillColor?: string;
  fillMode?: FillMode;
};

export type BoxShapeElement = BaseElement & {
  kind: "box";
  shape: BoxShapeKind;
  x: number;
  y: number;
  width: number;
  height: number;
  /** 描边色。 */
  color: string;
  /** 独立填充色（未设置时兼容旧文档回退使用 color）。 */
  fillColor?: string;
  strokeWidth: number;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
  cornerStyle?: CornerStyle;
  /** 图形内部绑定文字。 */
  boundText?: BoundText;
  /** 可选节点副标题（用于架构图展示技术栈/职责补充，渲染在主标题下方）。 */
  sublabel?: string;
};

/** 架构分区/泳道分组框：带左上角标题标签，默认虚线或柔和淡底包裹子节点。 */
export type FrameElement = BaseElement & {
  kind: "frame";
  x: number;
  y: number;
  width: number;
  height: number;
  title?: string;
  color: string;
  fillColor?: string;
  strokeWidth: number;
  strokeStyle: StrokeStyle;
  cornerStyle?: CornerStyle;
};

export type LineElement = BaseElement & {
  kind: "line";
  shape: "line" | "arrow";
  x1: number;
  y1: number;
  x2: number;
  y2: number;
  /** 多段折线/曲线顶点列表（含起终点；长度 >= 2 时以此为准，与 x1/y1/x2/y2 同步维护）。 */
  points?: Point[];
  arrowType?: ArrowType;
  startArrowhead?: Arrowhead;
  endArrowhead?: Arrowhead;
  startBinding?: LineBinding | null;
  endBinding?: LineBinding | null;
  /** 线段中点线上文字标签。 */
  label?: BoundText;
  /** 可选由自动排版引擎（ELK）计算的防重叠标签中心点；拖拽重排或改点后自动回退到线段中点。 */
  labelPosition?: Point;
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
  /** 可选引线箭头指向终点坐标。 */
  pointer?: Point | null;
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
  fontFamily?: FontFamily;
  align?: TextAlign;
  /** 固定折行宽度（画布像素）；未设置时按最长行自动撑宽。 */
  width?: number;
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
  /** 可选无损裁剪区域（自然像素坐标）。 */
  crop?: ImageCrop | null;
};

/** 截图隐私打码块（实时对下层画面做马赛克或高斯模糊）。 */
export type RedactElement = BaseElement & {
  kind: "redact";
  x: number;
  y: number;
  width: number;
  height: number;
  mode: RedactMode;
  /** 马赛克块尺寸或模糊半径（4..32）。 */
  intensity: number;
};

/** 聚光灯焦点区域：压暗框外整幅画面，突出标注目标。 */
export type SpotlightElement = BaseElement & {
  kind: "spotlight";
  shape: "rect" | "ellipse";
  x: number;
  y: number;
  width: number;
  height: number;
  /** 框外遮罩压暗透明度（0.15..0.85）。 */
  dimOpacity: number;
  cornerStyle?: CornerStyle;
};

export type SketchElement =
  | FreehandElement
  | BoxShapeElement
  | FrameElement
  | LineElement
  | CalloutElement
  | TextElement
  | ImageElement
  | RedactElement
  | SpotlightElement;

export type SketchBackgroundImage = {
  src: string;
  naturalWidth: number;
  naturalHeight: number;
  /** 顺时针旋转角度。 */
  rotate: 0 | 90 | 180 | 270;
  /** 原图自然像素坐标下的无损裁剪区域。 */
  crop?: ImageCrop | null;
};

export type SketchDocument = {
  version: 1;
  /** 可选自然语言标题（同步用于会话工件列表与版本命名）。 */
  title?: string;
  /** 可选单图覆盖风格预设；省略时跟随用户全局 `sketchStyle`（默认 hand-drawn）。 */
  style?: SketchStylePreset;
  /** 画布模式：infinite（无限画布）或 fixed（固定画幅）；缺省时兼容旧文档视为 fixed。 */
  canvasMode?: CanvasMode;
  /** 逻辑画布像素尺寸（fixed 模式与底图模式使用；infinite 模式下仅作为初始参考视窗）。 */
  width: number;
  height: number;
  background: CanvasBackground;
  /** 可选自定义画布底色（当 background 不为 transparent 且用户选择自定义底色时生效）。 */
  backgroundColor?: string;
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

/** 描边/前景色板（含墨黑与纯白，覆盖浅深色画布高对比度需求）。 */
export const SKETCH_PALETTE = [
  "#111111", // 墨黑
  "#ffffff", // 纯白
  "#646872", // 中灰
  "#c63a24", // 砖红
  "#df7820", // 橙
  "#eab308", // 明黄
  "#2f9e44", // 翠绿
  "#0c8599", // 青蓝
  "#3568e8", // 宝蓝
  "#6741d9", // 靛紫
  "#c2255c", // 玫红
  "#7c3f12", // 深棕
] as const;

/** 柔和填充色板（配合独立填充色，适合架构图与流程图区块）。 */
export const SKETCH_FILL_PALETTE = [
  "transparent",
  "#ffffff",
  "#f1f3f5",
  "#ffe3e3",
  "#fff4e6",
  "#fff9db",
  "#ebfbee",
  "#e3fafc",
  "#e7f5ff",
  "#f3f0ff",
  "#fff0f6",
  "#18181b",
] as const;

export const MAX_CANVAS_EDGE = 2048;
export const MIN_BACKGROUND_EDGE = 800;

export function createEmptyDocument(
  aspect: AspectPreset = "1:1",
  canvasMode: CanvasMode = "fixed",
  style?: SketchStylePreset,
): SketchDocument {
  const { width, height } = ASPECT_DIMENSIONS[aspect];
  return {
    version: 1,
    ...(style ? { style } : {}),
    canvasMode,
    width,
    height,
    background: canvasMode === "infinite" ? "grid" : "white",
    backgroundImage: null,
    elements: [],
  };
}

/** 判定文档当前是否处于无限画布模式（有底图时始终以底图坐标系为基准，但允许外扩批注）。 */
export function isInfiniteCanvas(doc: SketchDocument): boolean {
  return doc.canvasMode === "infinite" && !doc.backgroundImage;
}

/** 获取有效背景底图尺寸（考虑裁剪与 90°/270° 旋转）。 */
export function getEffectiveBackgroundDimensions(bg: SketchBackgroundImage): {
  width: number;
  height: number;
} {
  const srcW = bg.crop ? bg.crop.width : bg.naturalWidth;
  const srcH = bg.crop ? bg.crop.height : bg.naturalHeight;
  return fitBackgroundCanvasSize(srcW, srcH, bg.rotate);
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

/** 归一化读取直线/箭头的完整控制点列（兼容仅含 x1/y1/x2/y2 的旧文档）。 */
export function getLinePoints(el: LineElement): Point[] {
  if (el.points && el.points.length >= 2) {
    return el.points;
  }
  return [
    { x: el.x1, y: el.y1 },
    { x: el.x2, y: el.y2 },
  ];
}

/** 用新点列更新直线/箭头，保持 x1/y1/x2/y2 与 points 严格同步。 */
export function withLinePoints(el: LineElement, points: Point[]): LineElement {
  const safe =
    points.length >= 2
      ? points.map((p) => ({ x: p.x, y: p.y }))
      : [
          { x: el.x1, y: el.y1 },
          { x: el.x2, y: el.y2 },
        ];
  const first = safe[0];
  const last = safe[safe.length - 1];
  return {
    ...el,
    x1: first.x,
    y1: first.y,
    x2: last.x,
    y2: last.y,
    points: safe,
  };
}

/** 读取箭头起终点样式（兼容未显式填写端点的旧数据）。 */
export function getLineArrowheads(el: LineElement): { start: Arrowhead; end: Arrowhead } {
  return {
    start: el.startArrowhead ?? "none",
    end: el.endArrowhead ?? (el.shape === "arrow" ? "arrow" : "none"),
  };
}

/** 深克隆单个元素（用于复制、剪贴板、历史与跨次编辑隔离）。 */
export function cloneElement(el: SketchElement): SketchElement {
  const groupIds = el.groupIds ? [...el.groupIds] : undefined;
  switch (el.kind) {
    case "stroke":
      return {
        ...el,
        groupIds,
        points: el.points.map((pt) => [pt[0], pt[1], pt[2]] as StrokePoint),
      };
    case "box":
      return {
        ...el,
        groupIds,
        boundText: el.boundText ? { ...el.boundText } : undefined,
      };
    case "frame":
      return {
        ...el,
        groupIds,
      };
    case "line":
      return {
        ...el,
        groupIds,
        points: el.points ? el.points.map((p) => ({ x: p.x, y: p.y })) : undefined,
        startBinding: el.startBinding
          ? { ...el.startBinding, anchor: { ...el.startBinding.anchor } }
          : el.startBinding,
        endBinding: el.endBinding
          ? { ...el.endBinding, anchor: { ...el.endBinding.anchor } }
          : el.endBinding,
        label: el.label ? { ...el.label } : undefined,
        labelPosition: el.labelPosition ? { ...el.labelPosition } : undefined,
      };
    case "callout":
      return {
        ...el,
        groupIds,
        pointer: el.pointer ? { ...el.pointer } : el.pointer,
      };
    case "image":
      return {
        ...el,
        groupIds,
        crop: el.crop ? { ...el.crop } : el.crop,
      };
    default:
      return { ...el, groupIds };
  }
}

/** 克隆整份文档，避免外部状态突变。 */
export function cloneDocument(doc: SketchDocument): SketchDocument {
  return {
    ...doc,
    backgroundImage: doc.backgroundImage
      ? {
          ...doc.backgroundImage,
          crop: doc.backgroundImage.crop ? { ...doc.backgroundImage.crop } : null,
        }
      : null,
    elements: doc.elements.map(cloneElement),
  };
}
