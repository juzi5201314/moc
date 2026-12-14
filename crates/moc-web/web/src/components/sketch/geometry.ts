// 画板几何引擎、perfect-freehand 笔触轮廓、路由算法、打码/聚光灯、局部擦除、手绘图形识别与 Canvas 2D 渲染。
// 编辑预览与最终 PNG 导出共用 `renderDocument`，保证严格所见即所得。

import { nanoid } from "nanoid";
import { getStroke } from "perfect-freehand";
import { readDocumentFontSans } from "@/lib/fonts";
import {
  buildCurvedSvgPath,
  buildCylinderPaths,
  buildElbowSvgPath,
  buildRoughBoxPaths,
  buildRoughStrokePath,
  renderRoughPathsToCanvas,
} from "./rough-engine";
import {
  getSketchStyleConfig,
  resolveCanvasDark,
  resolveToneColors,
  type SketchStylePreset,
} from "./theme";
import {
  type Arrowhead,
  type Bounds,
  type BoxShapeElement,
  type CanvasBackground,
  type FillMode,
  type FontFamily,
  type FrameElement,
  type FreehandElement,
  getLineArrowheads,
  getLinePoints,
  type LineBinding,
  type LineElement,
  type Point,
  type RedactElement,
  type SketchDocument,
  type SketchElement,
  type SpotlightElement,
  type StrokePoint,
  type StrokeStyle,
  type TextAlign,
  type TextElement,
  withLinePoints,
} from "./types";

export const TEXT_LINE_HEIGHT_RATIO = 1.34;
const TEXT_PILL_PAD_X = 0.42;
const TEXT_PILL_PAD_Y = 0.22;
const HAND_FONT_STACK =
  '"Segoe Print", "Bradley Hand", "Chalkboard SE", "Comic Sans MS", "KaiTi", "STKaiti", cursive, sans-serif';
const MONO_FONT_STACK =
  'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", monospace';

export function resolveFontFamily(family: FontFamily = "sans"): string {
  if (family === "hand") return HAND_FONT_STACK;
  if (family === "mono") {
    if (typeof document !== "undefined") {
      const css = getComputedStyle(document.documentElement)
        .getPropertyValue("--moc-font-mono")
        .trim();
      if (css) return css;
    }
    return MONO_FONT_STACK;
  }
  return readDocumentFontSans();
}

/** 供高频渲染与命中检测复用的离屏测量 context。 */
let measureCtx: CanvasRenderingContext2D | null = null;
function getMeasureCtx(): CanvasRenderingContext2D | null {
  if (measureCtx) return measureCtx;
  if (typeof document === "undefined") return null;
  const canvas = document.createElement("canvas");
  measureCtx = canvas.getContext("2d");
  return measureCtx;
}

/** 供打码滤镜复用的离屏 canvas，避免高频渲染每帧分配 DOM。 */
let scratchCanvas: HTMLCanvasElement | null = null;
let scratchSmallCanvas: HTMLCanvasElement | null = null;
function getScratchCanvas(small = false): HTMLCanvasElement | null {
  if (typeof document === "undefined") return null;
  if (small) {
    if (!scratchSmallCanvas) scratchSmallCanvas = document.createElement("canvas");
    return scratchSmallCanvas;
  }
  if (!scratchCanvas) scratchCanvas = document.createElement("canvas");
  return scratchCanvas;
}

/** 静态笔触轮廓缓存：元素不可变，更新即换引用，WeakMap 自动回收无泄漏。 */
const strokePathCache = new WeakMap<
  FreehandElement,
  { d: string; path2d: Path2D | null; bounds: Bounds }
>();

export function getSvgPathFromStroke(points: number[][]): string {
  const len = points.length;
  if (len === 0) return "";
  if (len === 1) {
    const [x, y] = points[0];
    return `M ${x.toFixed(2)} ${y.toFixed(2)} Z`;
  }
  const parts: string[] = [];
  const first = points[0];
  const second = points[1];
  parts.push(
    `M ${first[0].toFixed(2)} ${first[1].toFixed(2)} Q ${first[0].toFixed(2)} ${first[1].toFixed(2)} ${((first[0] + second[0]) / 2).toFixed(2)} ${((first[1] + second[1]) / 2).toFixed(2)}`,
  );
  for (let i = 1; i < len - 1; i++) {
    const a = points[i];
    const b = points[i + 1];
    parts.push(
      `Q ${a[0].toFixed(2)} ${a[1].toFixed(2)} ${((a[0] + b[0]) / 2).toFixed(2)} ${((a[1] + b[1]) / 2).toFixed(2)}`,
    );
  }
  const last = points[len - 1];
  parts.push(
    `Q ${last[0].toFixed(2)} ${last[1].toFixed(2)} ${((last[0] + first[0]) / 2).toFixed(2)} ${((last[1] + first[1]) / 2).toFixed(2)} Z`,
  );
  return parts.join(" ");
}

function strokeOptions(el: FreehandElement) {
  if (el.brush === "highlighter") {
    return {
      size: el.size * 2.2,
      thinning: 0,
      smoothing: 0.65,
      streamline: 0.55,
      simulatePressure: false,
      start: { cap: true, taper: 0 },
      end: { cap: true, taper: 0 },
      last: true,
    };
  }
  return {
    size: el.size,
    thinning: 0.52,
    smoothing: 0.55,
    streamline: 0.45,
    simulatePressure: el.points.every((pt) => pt[2] === 0.5 || pt[2] === 0),
    start: { cap: true, taper: Math.min(el.size * 0.4, 8) },
    end: { cap: true, taper: Math.min(el.size * 0.4, 8) },
    last: true,
  };
}

export function getStrokeGeometry(el: FreehandElement): {
  d: string;
  path2d: Path2D | null;
  bounds: Bounds;
} {
  const cached = strokePathCache.get(el);
  if (cached) return cached;

  const outline = getStroke(el.points, strokeOptions(el));
  const d = getSvgPathFromStroke(outline);
  const path2d = typeof Path2D !== "undefined" && d ? new Path2D(d) : null;

  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  const src = outline.length > 0 ? outline : el.points;
  for (const pt of src) {
    if (pt[0] < minX) minX = pt[0];
    if (pt[1] < minY) minY = pt[1];
    if (pt[0] > maxX) maxX = pt[0];
    if (pt[1] > maxY) maxY = pt[1];
  }
  if (!Number.isFinite(minX)) {
    minX = 0;
    minY = 0;
    maxX = 0;
    maxY = 0;
  }
  const pad = el.brush === "highlighter" ? el.size * 0.6 : el.size * 0.2;
  const bounds: Bounds = {
    x: minX - pad,
    y: minY - pad,
    width: Math.max(2, maxX - minX + pad * 2),
    height: Math.max(2, maxY - minY + pad * 2),
  };
  const entry = { d, path2d, bounds };
  strokePathCache.set(el, entry);
  return entry;
}

function approxTextWidth(text: string, fontSize: number): number {
  let width = 0;
  for (const ch of text) {
    width += ch.charCodeAt(0) > 255 ? fontSize : fontSize * 0.58;
  }
  return width;
}

function measureLineWidth(
  text: string,
  fontSize: number,
  fontFamily: FontFamily,
  weight = 500,
): number {
  const ctx = getMeasureCtx();
  if (ctx) {
    ctx.font = `${weight} ${fontSize}px ${resolveFontFamily(fontFamily)}`;
    return ctx.measureText(text).width;
  }
  return approxTextWidth(text, fontSize);
}

/** 将文本按显式换行与可选 maxWidth 精确折行（兼容英文按词与中文逐字折行）。 */
export function layoutTextLines(
  text: string,
  fontSize: number,
  fontFamily: FontFamily = "sans",
  maxWidth?: number,
  weight = 500,
): { lines: string[]; maxLineWidth: number; lineHeight: number } {
  const rawLines = (text || " ").split(/\r?\n/);
  const lineHeight = fontSize * TEXT_LINE_HEIGHT_RATIO;
  const lines: string[] = [];
  let maxLineWidth = fontSize * 0.6;

  const limit = maxWidth && maxWidth > fontSize ? maxWidth : null;
  for (const paragraph of rawLines) {
    if (!limit || paragraph.length === 0) {
      lines.push(paragraph);
      const w = measureLineWidth(paragraph || " ", fontSize, fontFamily, weight);
      if (w > maxLineWidth) maxLineWidth = w;
      continue;
    }

    // 先按空白拆词；若单个 token 超宽则逐字符拆分（自动覆盖无空格中文段落）
    const tokens = paragraph.match(/\S+\s*|\s+/g) ?? [paragraph];
    let current = "";
    for (const token of tokens) {
      const candidate = current + token;
      if (measureLineWidth(candidate, fontSize, fontFamily, weight) <= limit) {
        current = candidate;
        continue;
      }
      if (current) {
        lines.push(current.trimEnd());
        const w = measureLineWidth(current.trimEnd() || " ", fontSize, fontFamily, weight);
        if (w > maxLineWidth) maxLineWidth = w;
        current = "";
      }
      if (measureLineWidth(token, fontSize, fontFamily, weight) <= limit) {
        current = token;
      } else {
        for (const ch of token) {
          const next = current + ch;
          if (current && measureLineWidth(next, fontSize, fontFamily, weight) > limit) {
            lines.push(current);
            const w = measureLineWidth(current, fontSize, fontFamily, weight);
            if (w > maxLineWidth) maxLineWidth = w;
            current = ch;
          } else {
            current = next;
          }
        }
      }
    }
    lines.push(current);
    const w = measureLineWidth(current || " ", fontSize, fontFamily, weight);
    if (w > maxLineWidth) maxLineWidth = w;
  }

  if (lines.length === 0) lines.push("");
  return {
    lines,
    maxLineWidth: limit ? Math.max(limit, maxLineWidth) : maxLineWidth,
    lineHeight,
  };
}

/** 测量独立文字元素的逻辑包围盒。 */
export function measureTextBounds(
  el: Pick<TextElement, "x" | "y" | "text" | "fontSize" | "pill" | "fontFamily" | "width">,
): {
  bounds: Bounds;
  lines: string[];
  lineHeight: number;
  padX: number;
  padY: number;
  contentWidth: number;
} {
  const family = el.fontFamily ?? "sans";
  const layout = layoutTextLines(el.text, el.fontSize, family, el.width);
  const contentWidth = el.width ? Math.max(el.width, el.fontSize) : layout.maxLineWidth;
  const padX = el.pill ? el.fontSize * TEXT_PILL_PAD_X : 0;
  const padY = el.pill ? el.fontSize * TEXT_PILL_PAD_Y : 0;
  const contentHeight = layout.lines.length * layout.lineHeight;
  return {
    lines: layout.lines,
    lineHeight: layout.lineHeight,
    padX,
    padY,
    contentWidth,
    bounds: {
      x: el.x - padX,
      y: el.y - padY,
      width: contentWidth + padX * 2,
      height: contentHeight + padY * 2,
    },
  };
}

/** 返回箭头/直线标签的中心点：优先使用 ELK 防重叠坐标，否则取折线中点。 */
export function getLineLabelCenter(el: LineElement, pathPoints: readonly Point[]): Point {
  if (el.labelPosition) return el.labelPosition;
  return pointAlongPolyline(pathPoints, 0.5).point;
}

/** 计算单个元素在未旋转局部坐标系下的轴对齐包围盒。 */
export function getElementLocalBounds(el: SketchElement): Bounds {
  switch (el.kind) {
    case "stroke":
      return getStrokeGeometry(el).bounds;
    case "box":
    case "frame":
    case "redact":
    case "spotlight":
      return {
        x: Math.min(el.x, el.x + el.width),
        y: Math.min(el.y, el.y + el.height),
        width: Math.max(1, Math.abs(el.width)),
        height: Math.max(1, Math.abs(el.height)),
      };
    case "line": {
      const pts = getLinePoints(el);
      let minX = Number.POSITIVE_INFINITY;
      let minY = Number.POSITIVE_INFINITY;
      let maxX = Number.NEGATIVE_INFINITY;
      let maxY = Number.NEGATIVE_INFINITY;
      for (const p of pts) {
        if (p.x < minX) minX = p.x;
        if (p.y < minY) minY = p.y;
        if (p.x > maxX) maxX = p.x;
        if (p.y > maxY) maxY = p.y;
      }
      if (el.labelPosition && el.label?.text.trim()) {
        const fs = el.label.fontSize ?? 13;
        const laid = layoutTextLines(el.label.text, fs, el.label.fontFamily ?? "sans");
        const hw = laid.maxLineWidth / 2 + 8;
        const hh = (laid.lines.length * laid.lineHeight) / 2 + 4;
        minX = Math.min(minX, el.labelPosition.x - hw);
        maxX = Math.max(maxX, el.labelPosition.x + hw);
        minY = Math.min(minY, el.labelPosition.y - hh);
        maxY = Math.max(maxY, el.labelPosition.y + hh);
      }
      return {
        x: minX,
        y: minY,
        width: Math.max(1, maxX - minX),
        height: Math.max(1, maxY - minY),
      };
    }
    case "callout": {
      let minX = el.x - el.radius;
      let minY = el.y - el.radius;
      let maxX = el.x + el.radius;
      let maxY = el.y + el.radius;
      if (el.pointer) {
        minX = Math.min(minX, el.pointer.x);
        minY = Math.min(minY, el.pointer.y);
        maxX = Math.max(maxX, el.pointer.x);
        maxY = Math.max(maxY, el.pointer.y);
      }
      return {
        x: minX,
        y: minY,
        width: Math.max(2, maxX - minX),
        height: Math.max(2, maxY - minY),
      };
    }
    case "text":
      return measureTextBounds(el).bounds;
    case "image":
      return {
        x: el.x,
        y: el.y,
        width: Math.max(1, el.width),
        height: Math.max(1, el.height),
      };
  }
}

export function getBoundsCenter(b: Bounds): Point {
  return { x: b.x + b.width / 2, y: b.y + b.height / 2 };
}

export function rotatePoint(point: Point, center: Point, angle: number): Point {
  if (angle === 0) return point;
  const cos = Math.cos(angle);
  const sin = Math.sin(angle);
  const dx = point.x - center.x;
  const dy = point.y - center.y;
  return {
    x: center.x + dx * cos - dy * sin,
    y: center.y + dx * sin + dy * cos,
  };
}

/** 计算单个元素旋转后的画布外接包围盒。 */
export function getElementWorldBounds(el: SketchElement): Bounds {
  const local = getElementLocalBounds(el);
  if (!el.rotation) return local;
  const center = getBoundsCenter(local);
  const corners = [
    rotatePoint({ x: local.x, y: local.y }, center, el.rotation),
    rotatePoint({ x: local.x + local.width, y: local.y }, center, el.rotation),
    rotatePoint({ x: local.x + local.width, y: local.y + local.height }, center, el.rotation),
    rotatePoint({ x: local.x, y: local.y + local.height }, center, el.rotation),
  ];
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const c of corners) {
    if (c.x < minX) minX = c.x;
    if (c.y < minY) minY = c.y;
    if (c.x > maxX) maxX = c.x;
    if (c.y > maxY) maxY = c.y;
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

export function unionBounds(list: readonly Bounds[]): Bounds | null {
  if (list.length === 0) return null;
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const b of list) {
    if (b.x < minX) minX = b.x;
    if (b.y < minY) minY = b.y;
    if (b.x + b.width > maxX) maxX = b.x + b.width;
    if (b.y + b.height > maxY) maxY = b.y + b.height;
  }
  return { x: minX, y: minY, width: maxX - minX, height: maxY - minY };
}

export function boundsIntersect(a: Bounds, b: Bounds): boolean {
  return (
    a.x <= b.x + b.width && a.x + a.width >= b.x && a.y <= b.y + b.height && a.y + a.height >= b.y
  );
}

/** 判断包围盒 `inner` 是否完全被 `outer` 包裹（用于 Wrap 框选模式）。 */
export function boundsContains(outer: Bounds, inner: Bounds): boolean {
  return (
    inner.x >= outer.x &&
    inner.y >= outer.y &&
    inner.x + inner.width <= outer.x + outer.width &&
    inner.y + inner.height <= outer.y + outer.height
  );
}

export function pointInBounds(p: Point, b: Bounds, pad = 0): boolean {
  return (
    p.x >= b.x - pad &&
    p.x <= b.x + b.width + pad &&
    p.y >= b.y - pad &&
    p.y <= b.y + b.height + pad
  );
}

/** 点到线段的最短距离。 */
export function distanceToSegment(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lenSq = dx * dx + dy * dy;
  if (lenSq === 0) return Math.hypot(p.x - a.x, p.y - a.y);
  const t = Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lenSq));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

// ============================================================================
// 箭头绑定、正交路由（Elbow）与曲线/折线采样
// ============================================================================

/** 计算从目标元素发出指向 `toward` 的边缘交点及外法线（支持旋转与椭圆/矩形）。 */
export function computeBindingEdgePoint(
  target: SketchElement,
  binding: LineBinding,
  toward: Point,
): { point: Point; normal: Point } {
  const local = getElementLocalBounds(target);
  const center = getBoundsCenter(local);
  const rx = Math.max(1, local.width / 2);
  const ry = Math.max(1, local.height / 2);
  const gap = Math.max(0, binding.gap);

  // 若用户显式吸附了特定边/角锚点（anchor 非原点），直接使用该局部锚点方向；否则朝向对端点求交点
  let dirLocal: Point;
  const anchorLen = Math.hypot(binding.anchor.x, binding.anchor.y);
  if (anchorLen > 0.15) {
    dirLocal = { x: binding.anchor.x * rx, y: binding.anchor.y * ry };
  } else {
    const towardLocal = target.rotation ? rotatePoint(toward, center, -target.rotation) : toward;
    dirLocal = { x: towardLocal.x - center.x, y: towardLocal.y - center.y };
  }

  let edgeLocal: Point;
  let normalLocal: Point;
  const isEllipse =
    (target.kind === "box" && target.shape === "ellipse") ||
    (target.kind === "spotlight" && target.shape === "ellipse") ||
    target.kind === "callout";
  const isDiamond = target.kind === "box" && target.shape === "diamond";

  if (Math.hypot(dirLocal.x, dirLocal.y) < 0.001) {
    edgeLocal = { x: center.x + rx + gap, y: center.y };
    normalLocal = { x: 1, y: 0 };
  } else if (isDiamond) {
    // 射线与菱形 |x|/rx + |y|/ry = 1 精确斜边交点
    const denom = Math.abs(dirLocal.x) / rx + Math.abs(dirLocal.y) / ry;
    const t = denom > 1e-6 ? 1 / denom : 1;
    const ex = dirLocal.x * t;
    const ey = dirLocal.y * t;
    const nx = (Math.sign(dirLocal.x) || 1) / rx;
    const ny = (Math.sign(dirLocal.y) || 1) / ry;
    const nLen = Math.hypot(nx, ny) || 1;
    normalLocal = { x: nx / nLen, y: ny / nLen };
    edgeLocal = {
      x: center.x + ex + normalLocal.x * gap,
      y: center.y + ey + normalLocal.y * gap,
    };
  } else if (isEllipse) {
    const angle = Math.atan2(dirLocal.y / ry, dirLocal.x / rx);
    const ex = Math.cos(angle) * rx;
    const ey = Math.sin(angle) * ry;
    const nx = ex / (rx * rx);
    const ny = ey / (ry * ry);
    const nLen = Math.hypot(nx, ny) || 1;
    normalLocal = { x: nx / nLen, y: ny / nLen };
    edgeLocal = {
      x: center.x + ex + normalLocal.x * gap,
      y: center.y + ey + normalLocal.y * gap,
    };
  } else {
    // 射线与轴对齐矩形相交
    const tx = Math.abs(dirLocal.x) > 1e-6 ? rx / Math.abs(dirLocal.x) : Number.POSITIVE_INFINITY;
    const ty = Math.abs(dirLocal.y) > 1e-6 ? ry / Math.abs(dirLocal.y) : Number.POSITIVE_INFINITY;
    const t = Math.min(tx, ty);
    const ex = dirLocal.x * t;
    const ey = dirLocal.y * t;
    if (tx <= ty) {
      normalLocal = { x: Math.sign(dirLocal.x) || 1, y: 0 };
    } else {
      normalLocal = { x: 0, y: Math.sign(dirLocal.y) || 1 };
    }
    edgeLocal = {
      x: center.x + ex + normalLocal.x * gap,
      y: center.y + ey + normalLocal.y * gap,
    };
  }

  if (!target.rotation) {
    return { point: edgeLocal, normal: normalLocal };
  }
  return {
    point: rotatePoint(edgeLocal, center, target.rotation),
    normal: rotatePoint(normalLocal, { x: 0, y: 0 }, target.rotation),
  };
}

/** 生成正交直角（Elbow）路径点列：2 点自动路由，多点正交化折段。 */
export function computeElbowRoute(
  points: readonly Point[],
  startNormal?: Point,
  endNormal?: Point,
): Point[] {
  if (points.length < 2) return [...points];
  if (points.length === 2) {
    const a = points[0];
    const b = points[1];
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    if (Math.abs(dx) < 2 || Math.abs(dy) < 2) return [a, b];

    // 根据起终点主方向或绑定法线选择水平优先或垂直优先的 Z/L 型折线
    const startHoriz = startNormal
      ? Math.abs(startNormal.x) >= Math.abs(startNormal.y)
      : Math.abs(dx) >= Math.abs(dy);
    const endHoriz = endNormal
      ? Math.abs(endNormal.x) >= Math.abs(endNormal.y)
      : Math.abs(dx) >= Math.abs(dy);

    if (startHoriz && !endHoriz) {
      return [a, { x: b.x, y: a.y }, b];
    }
    if (!startHoriz && endHoriz) {
      return [a, { x: a.x, y: b.y }, b];
    }
    if (startHoriz) {
      const midX = (a.x + b.x) / 2;
      return [a, { x: midX, y: a.y }, { x: midX, y: b.y }, b];
    }
    const midY = (a.y + b.y) / 2;
    return [a, { x: a.x, y: midY }, { x: b.x, y: midY }, b];
  }

  // 多点正交化：保留用户拖出的中间控制点并按主轴折成直角段
  const out: Point[] = [points[0]];
  for (let i = 1; i < points.length; i++) {
    const prev = out[out.length - 1];
    const curr = points[i];
    if (Math.abs(curr.x - prev.x) >= 2 && Math.abs(curr.y - prev.y) >= 2) {
      if (Math.abs(curr.x - prev.x) >= Math.abs(curr.y - prev.y)) {
        out.push({ x: curr.x, y: prev.y });
      } else {
        out.push({ x: prev.x, y: curr.y });
      }
    }
    out.push(curr);
  }
  return out;
}

/** 解析直线/箭头实际用于绘制与命中检测的折线点列（处理弯曲采样与正交路由）。 */
export function getLineRenderPoints(
  el: LineElement,
  elements?: readonly SketchElement[],
): { controlPoints: Point[]; pathPoints: Point[] } {
  const controlPoints = getLinePoints(el).map((p) => ({ x: p.x, y: p.y }));
  let startNormal: Point | undefined;
  let endNormal: Point | undefined;

  if (elements) {
    if (el.startBinding) {
      const target = elements.find((item) => item.id === el.startBinding?.elementId);
      if (target) {
        const res = computeBindingEdgePoint(target, el.startBinding, controlPoints[1]);
        controlPoints[0] = res.point;
        startNormal = res.normal;
      }
    }
    if (el.endBinding) {
      const target = elements.find((item) => item.id === el.endBinding?.elementId);
      if (target) {
        const res = computeBindingEdgePoint(
          target,
          el.endBinding,
          controlPoints[controlPoints.length - 2],
        );
        controlPoints[controlPoints.length - 1] = res.point;
        endNormal = res.normal;
      }
    }
  }

  const arrowType = el.arrowType ?? "sharp";
  if (arrowType === "elbow") {
    return {
      controlPoints,
      pathPoints: computeElbowRoute(controlPoints, startNormal, endNormal),
    };
  }
  if (arrowType === "curved" && controlPoints.length >= 3) {
    // 采样平滑二次贝塞尔中点曲线用于精准命中检测与中点标签定位
    const sampled: Point[] = [controlPoints[0]];
    const stepsPerSeg = 14;
    for (let i = 1; i < controlPoints.length - 1; i++) {
      const p0 =
        i === 1
          ? controlPoints[0]
          : {
              x: (controlPoints[i - 1].x + controlPoints[i].x) / 2,
              y: (controlPoints[i - 1].y + controlPoints[i].y) / 2,
            };
      const ctrl = controlPoints[i];
      const p2 =
        i === controlPoints.length - 2
          ? controlPoints[controlPoints.length - 1]
          : {
              x: (controlPoints[i].x + controlPoints[i + 1].x) / 2,
              y: (controlPoints[i].y + controlPoints[i + 1].y) / 2,
            };
      for (let s = 1; s <= stepsPerSeg; s++) {
        const t = s / stepsPerSeg;
        const inv = 1 - t;
        sampled.push({
          x: inv * inv * p0.x + 2 * inv * t * ctrl.x + t * t * p2.x,
          y: inv * inv * p0.y + 2 * inv * t * ctrl.y + t * t * p2.y,
        });
      }
    }
    return { controlPoints, pathPoints: sampled };
  }
  return { controlPoints, pathPoints: controlPoints };
}

/** 沿折线按弧长比例 `ratio`（默认 0.5 中点）求点坐标与切线角度。 */
export function pointAlongPolyline(
  pts: readonly Point[],
  ratio = 0.5,
): { point: Point; angle: number } {
  if (pts.length === 0) return { point: { x: 0, y: 0 }, angle: 0 };
  if (pts.length === 1) return { point: pts[0], angle: 0 };

  let total = 0;
  const segLens: number[] = [];
  for (let i = 1; i < pts.length; i++) {
    const len = Math.hypot(pts[i].x - pts[i - 1].x, pts[i].y - pts[i - 1].y);
    segLens.push(len);
    total += len;
  }
  if (total < 1e-4) return { point: pts[0], angle: 0 };

  const target = Math.max(0, Math.min(1, ratio)) * total;
  let acc = 0;
  for (let i = 0; i < segLens.length; i++) {
    const seg = segLens[i];
    if (acc + seg >= target || i === segLens.length - 1) {
      const t = seg > 1e-4 ? (target - acc) / seg : 0;
      const a = pts[i];
      const b = pts[i + 1];
      return {
        point: { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t },
        angle: Math.atan2(b.y - a.y, b.x - a.x),
      };
    }
    acc += seg;
  }
  return { point: pts[pts.length - 1], angle: 0 };
}

// ============================================================================
// 命中检测、局部切分橡皮擦与手绘图形识别
// ============================================================================

/** 判断画布点是否命中元素；`allowHollowInterior` 为 true 时空心图形内部也可命中（用于双击编辑或已选拖拽）。 */
export function hitTestElement(
  el: SketchElement,
  point: Point,
  tolerance = 10,
  options?: { allowHollowInterior?: boolean; elements?: readonly SketchElement[] },
): boolean {
  const local = getElementLocalBounds(el);
  const center = getBoundsCenter(local);
  const p = el.rotation ? rotatePoint(point, center, -el.rotation) : point;

  const pad =
    tolerance +
    (el.kind === "box" || el.kind === "frame" || el.kind === "line" ? el.strokeWidth : 0);
  if (
    p.x < local.x - pad ||
    p.x > local.x + local.width + pad ||
    p.y < local.y - pad ||
    p.y > local.y + local.height + pad
  ) {
    // 线上标签可能轻微超出两顶点包围盒，单独补充检测
    if (el.kind === "line" && el.label?.text.trim()) {
      const { pathPoints } = getLineRenderPoints(el, options?.elements);
      const mid = getLineLabelCenter(el, pathPoints);
      const fs = el.label.fontSize ?? 16;
      const layout = layoutTextLines(el.label.text, fs, el.label.fontFamily ?? "sans");
      const bw = layout.maxLineWidth + 16;
      const bh = layout.lines.length * layout.lineHeight + 8;
      if (
        Math.abs(p.x - mid.x) <= bw / 2 + tolerance &&
        Math.abs(p.y - mid.y) <= bh / 2 + tolerance
      ) {
        return true;
      }
    }
    return false;
  }

  switch (el.kind) {
    case "stroke": {
      const thresh = Math.max(
        tolerance,
        el.brush === "highlighter" ? el.size * 1.2 : el.size * 0.65,
      );
      if (el.points.length === 1) {
        return Math.hypot(p.x - el.points[0][0], p.y - el.points[0][1]) <= thresh;
      }
      for (let i = 1; i < el.points.length; i++) {
        const prev = el.points[i - 1];
        const curr = el.points[i];
        if (
          distanceToSegment(p, { x: prev[0], y: prev[1] }, { x: curr[0], y: curr[1] }) <= thresh
        ) {
          return true;
        }
      }
      // 有填充色时内部也可命中
      return Boolean(el.fillColor && el.fillColor !== "transparent" && el.fillMode !== "none");
    }
    case "box": {
      const filled =
        el.fillMode !== "none" ||
        Boolean(el.boundText?.text.trim()) ||
        Boolean(el.sublabel?.trim()) ||
        Boolean(options?.allowHollowInterior);
      const halfStroke = Math.max(tolerance, el.strokeWidth / 2 + 3);
      if (el.shape === "ellipse") {
        const rx = Math.max(1, local.width / 2);
        const ry = Math.max(1, local.height / 2);
        const nx = (p.x - center.x) / rx;
        const ny = (p.y - center.y) / ry;
        const dist = Math.hypot(nx, ny);
        if (filled) return dist <= 1 + halfStroke / Math.min(rx, ry);
        const rxOut = rx + halfStroke;
        const ryOut = ry + halfStroke;
        const rxIn = Math.max(0.1, rx - halfStroke);
        const ryIn = Math.max(0.1, ry - halfStroke);
        const out = Math.hypot((p.x - center.x) / rxOut, (p.y - center.y) / ryOut);
        const inner = Math.hypot((p.x - center.x) / rxIn, (p.y - center.y) / ryIn);
        return out <= 1 && (rx <= halfStroke || ry <= halfStroke || inner >= 1);
      }
      if (el.shape === "diamond") {
        const rx = Math.max(1, local.width / 2);
        const ry = Math.max(1, local.height / 2);
        const norm = Math.abs(p.x - center.x) / rx + Math.abs(p.y - center.y) / ry;
        const margin = halfStroke / Math.min(rx, ry);
        if (filled) return norm <= 1 + margin;
        return norm <= 1 + margin && norm >= Math.max(0, 1 - margin);
      }
      if (filled) return true;
      const onLeft = Math.abs(p.x - local.x) <= halfStroke;
      const onRight = Math.abs(p.x - (local.x + local.width)) <= halfStroke;
      const onTop = Math.abs(p.y - local.y) <= halfStroke;
      const onBottom = Math.abs(p.y - (local.y + local.height)) <= halfStroke;
      return onLeft || onRight || onTop || onBottom;
    }
    case "frame": {
      if (options?.allowHollowInterior) return true;
      const halfStroke = Math.max(tolerance, el.strokeWidth / 2 + 6);
      const onLeft = Math.abs(p.x - local.x) <= halfStroke;
      const onRight = Math.abs(p.x - (local.x + local.width)) <= halfStroke;
      const onTop = Math.abs(p.y - local.y) <= halfStroke;
      const onBottom = Math.abs(p.y - (local.y + local.height)) <= halfStroke;
      if (onLeft || onRight || onTop || onBottom) return true;
      if (el.title?.trim()) {
        const titleW = Math.min(local.width - 16, Math.max(80, approxTextWidth(el.title, 13) + 28));
        if (p.x >= local.x && p.x <= local.x + titleW && p.y >= local.y && p.y <= local.y + 32) {
          return true;
        }
      }
      return false;
    }
    case "line": {
      const thresh = Math.max(tolerance, el.strokeWidth * 0.8 + 5);
      const { pathPoints } = getLineRenderPoints(el, options?.elements);
      for (let i = 1; i < pathPoints.length; i++) {
        if (distanceToSegment(p, pathPoints[i - 1], pathPoints[i]) <= thresh) {
          return true;
        }
      }
      if (el.label?.text.trim()) {
        const mid = getLineLabelCenter(el, pathPoints);
        const fs = el.label.fontSize ?? 16;
        const layout = layoutTextLines(el.label.text, fs, el.label.fontFamily ?? "sans");
        const bw = layout.maxLineWidth + 16;
        const bh = layout.lines.length * layout.lineHeight + 8;
        if (Math.abs(p.x - mid.x) <= bw / 2 && Math.abs(p.y - mid.y) <= bh / 2) {
          return true;
        }
      }
      return false;
    }
    case "callout": {
      if (Math.hypot(p.x - el.x, p.y - el.y) <= el.radius + tolerance * 0.6) return true;
      if (el.pointer) {
        return distanceToSegment(p, { x: el.x, y: el.y }, el.pointer) <= Math.max(tolerance, 8);
      }
      return false;
    }
    case "text":
    case "image":
    case "redact":
    case "spotlight":
      return true;
  }
}

/** 橡皮擦轨迹线段与元素的相交判定（线段采样检测，轻量且不漏擦细线）。 */
export function segmentHitsElement(
  el: SketchElement,
  a: Point,
  b: Point,
  eraserRadius: number,
  elements?: readonly SketchElement[],
): boolean {
  const dist = Math.hypot(b.x - a.x, b.y - a.y);
  const step = Math.max(4, eraserRadius * 0.5);
  const steps = Math.max(1, Math.ceil(dist / step));
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const sample = { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
    if (hitTestElement(el, sample, eraserRadius, { elements })) return true;
  }
  return false;
}

/**
 * 局部切分橡皮擦：用橡皮轨迹线段 (segA -> segB) 精确切分自由笔迹。
 * - 若完全未命中，返回原 `[el]`（引用不变，零额外分配）；
 * - 若全部点被擦除，返回 `[]`；
 * - 若中间被擦断，返回剩余的多条独立子笔迹。
 */
export function splitStrokeByEraser(
  el: FreehandElement,
  segA: Point,
  segB: Point,
  eraserRadius: number,
): FreehandElement[] {
  if (el.points.length === 0) return [];
  const local = getElementLocalBounds(el);
  const center = getBoundsCenter(local);
  const a = el.rotation ? rotatePoint(segA, center, -el.rotation) : segA;
  const b = el.rotation ? rotatePoint(segB, center, -el.rotation) : segB;
  const thresh = Math.max(eraserRadius, el.size * 0.55);

  const eraseMask = new Uint8Array(el.points.length);
  let erasedCount = 0;
  for (let i = 0; i < el.points.length; i++) {
    const pt = el.points[i];
    if (distanceToSegment({ x: pt[0], y: pt[1] }, a, b) <= thresh) {
      eraseMask[i] = 1;
      erasedCount++;
    }
  }
  // 额外检查相邻笔迹段被橡皮横穿但两端点恰好在半径外的情况
  for (let i = 1; i < el.points.length; i++) {
    if (eraseMask[i - 1] && eraseMask[i]) continue;
    const p1 = { x: el.points[i - 1][0], y: el.points[i - 1][1] };
    const p2 = { x: el.points[i][0], y: el.points[i][1] };
    const mid = { x: (p1.x + p2.x) / 2, y: (p1.y + p2.y) / 2 };
    if (distanceToSegment(mid, a, b) <= thresh) {
      if (!eraseMask[i - 1]) {
        eraseMask[i - 1] = 1;
        erasedCount++;
      }
      if (!eraseMask[i]) {
        eraseMask[i] = 1;
        erasedCount++;
      }
    }
  }

  if (erasedCount === 0) return [el];
  if (erasedCount === el.points.length) return [];

  const chunks: StrokePoint[][] = [];
  let current: StrokePoint[] = [];
  for (let i = 0; i < el.points.length; i++) {
    if (eraseMask[i]) {
      if (current.length >= 2) chunks.push(current);
      current = [];
    } else {
      current.push([el.points[i][0], el.points[i][1], el.points[i][2]]);
    }
  }
  if (current.length >= 2) chunks.push(current);

  if (chunks.length === 0) return [];
  // 保持旋转变换下的视觉位置一致：把切分后各子段绕旧中心转到世界坐标，归零 rotation
  return chunks.map((pts) => {
    const worldPts: StrokePoint[] = el.rotation
      ? pts.map(([x, y, p]) => {
          const wp = rotatePoint({ x, y }, center, el.rotation);
          return [wp.x, wp.y, p];
        })
      : pts;
    return {
      ...el,
      id: nanoid(),
      rotation: 0,
      points: worldPts,
    };
  });
}

/**
 * 手绘自动识别规整图形（Draw to Shape，零外部依赖）：
 * 识别手绘一笔为直线、箭头、矩形或椭圆/正圆；无法可靠匹配时返回 null 保留手绘笔迹。
 */
export function recognizeDrawnShape(
  rawPoints: readonly StrokePoint[],
  style: {
    color: string;
    fillColor?: string;
    strokeWidth: number;
    fillMode: FillMode;
    strokeStyle: StrokeStyle;
    cornerStyle: "round" | "sharp";
  },
): BoxShapeElement | LineElement | null {
  if (rawPoints.length < 5) return null;

  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  let pathLen = 0;
  for (let i = 0; i < rawPoints.length; i++) {
    const [x, y] = rawPoints[i];
    if (x < minX) minX = x;
    if (y < minY) minY = y;
    if (x > maxX) maxX = x;
    if (y > maxY) maxY = y;
    if (i > 0) {
      pathLen += Math.hypot(x - rawPoints[i - 1][0], y - rawPoints[i - 1][1]);
    }
  }
  const w = maxX - minX;
  const h = maxY - minY;
  const diag = Math.hypot(w, h);
  if (diag < 24 || pathLen < 24) return null;

  const start: Point = { x: rawPoints[0][0], y: rawPoints[0][1] };
  const end: Point = {
    x: rawPoints[rawPoints.length - 1][0],
    y: rawPoints[rawPoints.length - 1][1],
  };
  const endDist = Math.hypot(end.x - start.x, end.y - start.y);

  // 1. 直线检测
  if (endDist > diag * 0.72 && pathLen < endDist * 1.24) {
    let maxDev = 0;
    for (const [x, y] of rawPoints) {
      const d = distanceToSegment({ x, y }, start, end);
      if (d > maxDev) maxDev = d;
    }
    if (maxDev < Math.max(12, endDist * 0.085)) {
      return withLinePoints(
        {
          id: nanoid(),
          kind: "line",
          shape: "line",
          x1: start.x,
          y1: start.y,
          x2: end.x,
          y2: end.y,
          arrowType: "sharp",
          startArrowhead: "none",
          endArrowhead: "none",
          color: style.color,
          strokeWidth: style.strokeWidth,
          strokeStyle: style.strokeStyle,
          rotation: 0,
          opacity: 1,
        },
        [start, end],
      );
    }
  }

  // 2. 手绘一笔箭头检测：找到距起点最远的尖端点，前段近似直线、尾段急折形成倒钩
  let tipIdx = 0;
  let maxFromStart = 0;
  for (let i = 1; i < rawPoints.length; i++) {
    const d = Math.hypot(rawPoints[i][0] - start.x, rawPoints[i][1] - start.y);
    if (d > maxFromStart) {
      maxFromStart = d;
      tipIdx = i;
    }
  }
  if (
    tipIdx >= Math.floor(rawPoints.length * 0.55) &&
    tipIdx < rawPoints.length - 2 &&
    maxFromStart > 36
  ) {
    const tip: Point = { x: rawPoints[tipIdx][0], y: rawPoints[tipIdx][1] };
    let shaftMaxDev = 0;
    for (let i = 0; i <= tipIdx; i++) {
      const d = distanceToSegment({ x: rawPoints[i][0], y: rawPoints[i][1] }, start, tip);
      if (d > shaftMaxDev) shaftMaxDev = d;
    }
    const barbDist = Math.hypot(end.x - tip.x, end.y - tip.y);
    if (
      shaftMaxDev < Math.max(14, maxFromStart * 0.1) &&
      barbDist >= Math.max(10, maxFromStart * 0.08) &&
      barbDist <= maxFromStart * 0.52 &&
      endDist < maxFromStart * 0.94
    ) {
      return withLinePoints(
        {
          id: nanoid(),
          kind: "line",
          shape: "arrow",
          x1: start.x,
          y1: start.y,
          x2: tip.x,
          y2: tip.y,
          arrowType: "sharp",
          startArrowhead: "none",
          endArrowhead: "arrow",
          color: style.color,
          strokeWidth: style.strokeWidth,
          strokeStyle: style.strokeStyle,
          rotation: 0,
          opacity: 1,
        },
        [start, tip],
      );
    }
  }

  // 3. 闭合图形检测（矩形 vs 椭圆/正圆）
  if (w > 18 && h > 18 && endDist < Math.max(44, diag * 0.38) && pathLen > (w + h) * 1.45) {
    const cx = (minX + maxX) / 2;
    const cy = (minY + maxY) / 2;
    const rx = Math.max(1, w / 2);
    const ry = Math.max(1, h / 2);
    const minHalf = Math.min(rx, ry);

    let ellipseSq = 0;
    let rectSq = 0;
    for (const [x, y] of rawPoints) {
      const nr = Math.hypot((x - cx) / rx, (y - cy) / ry);
      ellipseSq += (nr - 1) ** 2;
      const distEdge = Math.min(
        Math.abs(x - minX),
        Math.abs(x - maxX),
        Math.abs(y - minY),
        Math.abs(y - maxY),
      );
      rectSq += (distEdge / minHalf) ** 2;
    }
    const ellipseRms = Math.sqrt(ellipseSq / rawPoints.length);
    const rectRms = Math.sqrt(rectSq / rawPoints.length);

    if (Math.min(ellipseRms, rectRms) < 0.25) {
      const isEllipse = ellipseRms < rectRms * 0.94;
      let finalW = w;
      let finalH = h;
      let finalX = minX;
      let finalY = minY;
      // 接近正圆/正方形时轻微规整吸附
      const ratio = w / h;
      if (isEllipse && ratio > 0.86 && ratio < 1.16) {
        const side = (w + h) / 2;
        finalW = side;
        finalH = side;
        finalX = cx - side / 2;
        finalY = cy - side / 2;
      }
      return {
        id: nanoid(),
        kind: "box",
        shape: isEllipse ? "ellipse" : "rect",
        x: finalX,
        y: finalY,
        width: finalW,
        height: finalH,
        color: style.color,
        fillColor: style.fillColor,
        strokeWidth: style.strokeWidth,
        fillMode: style.fillMode,
        strokeStyle: style.strokeStyle,
        cornerStyle: style.cornerStyle,
        rotation: 0,
        opacity: 1,
      };
    }
  }

  return null;
}

// ============================================================================
// 元素空间变换（平移、缩放、旋转、多选旋转、水平/垂直翻转）
// ============================================================================

/** 按偏移平移单个元素。 */
export function translateElement(el: SketchElement, dx: number, dy: number): SketchElement {
  if (dx === 0 && dy === 0) return el;
  switch (el.kind) {
    case "stroke":
      return {
        ...el,
        points: el.points.map(([x, y, p]) => [x + dx, y + dy, p] as StrokePoint),
      };
    case "box":
    case "frame":
    case "text":
    case "image":
    case "redact":
    case "spotlight":
      return { ...el, x: el.x + dx, y: el.y + dy };
    case "callout":
      return {
        ...el,
        x: el.x + dx,
        y: el.y + dy,
        pointer: el.pointer ? { x: el.pointer.x + dx, y: el.pointer.y + dy } : el.pointer,
      };
    case "line": {
      const nextPts = getLinePoints(el).map((p) => ({ x: p.x + dx, y: p.y + dy }));
      const moved = withLinePoints(el, nextPts);
      return el.labelPosition
        ? {
            ...moved,
            labelPosition: { x: el.labelPosition.x + dx, y: el.labelPosition.y + dy },
          }
        : moved;
    }
  }
}

/** 绕任意公共中心点旋转单个元素（用于多选整体旋转）。 */
export function rotateElementAround(
  el: SketchElement,
  pivot: Point,
  deltaAngle: number,
): SketchElement {
  if (Math.abs(deltaAngle) < 1e-6) return el;
  if (el.kind === "line") {
    const nextPts = getLinePoints(el).map((p) => rotatePoint(p, pivot, deltaAngle));
    return withLinePoints({ ...el, labelPosition: undefined }, nextPts);
  }
  if (el.kind === "callout") {
    const nextCenter = rotatePoint({ x: el.x, y: el.y }, pivot, deltaAngle);
    return {
      ...el,
      x: nextCenter.x,
      y: nextCenter.y,
      pointer: el.pointer ? rotatePoint(el.pointer, pivot, deltaAngle) : el.pointer,
    };
  }
  const local = getElementLocalBounds(el);
  const oldCenter = getBoundsCenter(local);
  const newCenter = rotatePoint(oldCenter, pivot, deltaAngle);
  const shifted = translateElement(el, newCenter.x - oldCenter.x, newCenter.y - oldCenter.y);
  return { ...shifted, rotation: shifted.rotation + deltaAngle };
}

/** 在给定包围盒内水平或垂直镜像翻转单个元素。 */
export function flipElementInBounds(
  el: SketchElement,
  bounds: Bounds,
  axis: "horizontal" | "vertical",
): SketchElement {
  const cx = bounds.x + bounds.width / 2;
  const cy = bounds.y + bounds.height / 2;
  const flipPt = (p: Point): Point =>
    axis === "horizontal" ? { x: 2 * cx - p.x, y: p.y } : { x: p.x, y: 2 * cy - p.y };

  switch (el.kind) {
    case "stroke": {
      const local = getElementLocalBounds(el);
      const ec = getBoundsCenter(local);
      return {
        ...el,
        rotation: -el.rotation,
        points: el.points.map(([x, y, pr]) => {
          const wp = el.rotation ? rotatePoint({ x, y }, ec, el.rotation) : { x, y };
          const fp = flipPt(wp);
          return [fp.x, fp.y, pr] as StrokePoint;
        }),
      };
    }
    case "line": {
      const nextPts = getLinePoints(el).map(flipPt);
      return withLinePoints(
        {
          ...el,
          startBinding: null,
          endBinding: null,
          labelPosition: undefined,
        },
        nextPts,
      );
    }
    case "callout": {
      const c = flipPt({ x: el.x, y: el.y });
      return {
        ...el,
        x: c.x,
        y: c.y,
        pointer: el.pointer ? flipPt(el.pointer) : el.pointer,
      };
    }
    default: {
      const local = getElementLocalBounds(el);
      const ec = getBoundsCenter(local);
      const nextCenter = flipPt(ec);
      const shifted = translateElement(el, nextCenter.x - ec.x, nextCenter.y - ec.y);
      return { ...shifted, rotation: -shifted.rotation };
    }
  }
}

/** 随画布顺时针旋转 90° 同步变换单个矢量元素（`oldW × oldH` → `oldH × oldW`）。 */
export function rotateElement90CW(el: SketchElement, oldHeight: number): SketchElement {
  const rotPt = (x: number, y: number): Point => ({ x: oldHeight - y, y: x });
  switch (el.kind) {
    case "stroke":
      return {
        ...el,
        points: el.points.map(([x, y, p]) => [oldHeight - y, x, p] as StrokePoint),
      };
    case "line": {
      const nextPts = getLinePoints(el).map((p) => rotPt(p.x, p.y));
      return withLinePoints({ ...el, labelPosition: undefined }, nextPts);
    }
    case "callout": {
      const c = rotPt(el.x, el.y);
      return {
        ...el,
        x: c.x,
        y: c.y,
        pointer: el.pointer ? rotPt(el.pointer.x, el.pointer.y) : el.pointer,
      };
    }
    case "box":
    case "frame":
    case "redact":
    case "spotlight": {
      const local = getElementLocalBounds(el);
      const center = getBoundsCenter(local);
      const nextCenter = rotPt(center.x, center.y);
      return {
        ...el,
        x: nextCenter.x - local.height / 2,
        y: nextCenter.y - local.width / 2,
        width: local.height,
        height: local.width,
      };
    }
    case "image": {
      const local = getElementLocalBounds(el);
      const center = getBoundsCenter(local);
      const nextCenter = rotPt(center.x, center.y);
      return {
        ...el,
        x: nextCenter.x - local.width / 2,
        y: nextCenter.y - local.height / 2,
        rotation: el.rotation + Math.PI / 2,
      };
    }
    case "text": {
      const local = getElementLocalBounds(el);
      const center = getBoundsCenter(local);
      const nextCenter = rotPt(center.x, center.y);
      return {
        ...el,
        x: el.x + (nextCenter.x - center.x),
        y: el.y + (nextCenter.y - center.y),
      };
    }
  }
}

/** 将单个元素从旧包围盒线性映射到新包围盒（用于单选/多选缩放）。 */
export function resizeElementInBounds(
  el: SketchElement,
  from: Bounds,
  to: Bounds,
  options?: { resizeTextWrapWidthOnly?: boolean },
): SketchElement {
  const sx = from.width > 0.001 ? to.width / from.width : 1;
  const sy = from.height > 0.001 ? to.height / from.height : 1;
  const scaleAvg = (Math.abs(sx) + Math.abs(sy)) / 2;
  const mapX = (x: number) => to.x + (x - from.x) * sx;
  const mapY = (y: number) => to.y + (y - from.y) * sy;

  switch (el.kind) {
    case "stroke":
      return {
        ...el,
        size: Math.max(1, Math.min(96, el.size * scaleAvg)),
        points: el.points.map(([x, y, p]) => [mapX(x), mapY(y), p] as StrokePoint),
      };
    case "box":
    case "frame":
    case "redact":
    case "spotlight":
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        width: Math.max(4, el.width * sx),
        height: Math.max(4, el.height * sy),
      };
    case "line": {
      const nextPts = getLinePoints(el).map((p) => ({ x: mapX(p.x), y: mapY(p.y) }));
      return withLinePoints({ ...el, labelPosition: undefined }, nextPts);
    }
    case "callout":
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        radius: Math.max(12, Math.min(80, el.radius * scaleAvg)),
        pointer: el.pointer ? { x: mapX(el.pointer.x), y: mapY(el.pointer.y) } : el.pointer,
      };
    case "text": {
      if (options?.resizeTextWrapWidthOnly) {
        const padX = el.pill ? el.fontSize * TEXT_PILL_PAD_X : 0;
        return {
          ...el,
          x: to.x + padX,
          width: Math.max(el.fontSize * 2, Math.round(to.width - padX * 2)),
        };
      }
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        fontSize: Math.max(12, Math.min(140, Math.round(el.fontSize * scaleAvg))),
        width: el.width ? Math.max(el.fontSize * 2, Math.round(el.width * sx)) : undefined,
      };
    }
    case "image":
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        width: Math.max(16, el.width * sx),
        height: Math.max(16, el.height * sy),
      };
  }
}

// ============================================================================
// 色彩与路径辅助
// ============================================================================

/** 颜色相对亮度（0..1），用于决定序号圆标与文字胶囊的高对比度前景色。 */
export function colorLuminance(hex: string): number {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return 0.2;
  const n = Number.parseInt(m[1], 16);
  const r = ((n >> 16) & 255) / 255;
  const g = ((n >> 8) & 255) / 255;
  const b = (n & 255) / 255;
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** 将 hex 颜色转成指定透明度的 rgba 字符串。 */
export function colorWithAlpha(hex: string, alpha: number): string {
  const m = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!m) return hex;
  const n = Number.parseInt(m[1], 16);
  const r = (n >> 16) & 255;
  const g = (n >> 8) & 255;
  const b = n & 255;
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

/** 绘制圆角矩形路径（兼容所有 Canvas 2D 环境）。 */
export function traceRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
): void {
  const radius = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.arcTo(x + w, y, x + w, y + h, radius);
  ctx.arcTo(x + w, y + h, x, y + h, radius);
  ctx.arcTo(x, y + h, x, y, radius);
  ctx.arcTo(x, y, x + w, y, radius);
  ctx.closePath();
}

export function getStrokeDash(style: StrokeStyle, strokeWidth: number): number[] {
  if (style === "dashed") return [Math.max(8, strokeWidth * 2.5), Math.max(6, strokeWidth * 1.8)];
  if (style === "dotted") return [Math.max(1.5, strokeWidth * 0.4), Math.max(5, strokeWidth * 1.9)];
  return [];
}

/** 解析盒型元素实际填充色（优先独立 fillColor，兼容旧文档回退使用描边色）。 */
export function resolveBoxFillColor(el: BoxShapeElement): string {
  if (el.fillColor && el.fillColor !== "transparent") return el.fillColor;
  return el.color;
}

/** 在当前已构建的闭路径上填充（支持 solid / translucent / hachure / cross-hatch）。 */
function fillCurrentPath(
  ctx: CanvasRenderingContext2D,
  bounds: Bounds,
  fillMode: FillMode,
  fillColor: string,
  strokeWidth: number,
): void {
  if (fillMode === "none" || fillColor === "transparent") return;
  if (fillMode === "solid") {
    ctx.fillStyle = fillColor;
    ctx.fill();
    return;
  }
  if (fillMode === "translucent") {
    ctx.fillStyle = colorWithAlpha(fillColor, 0.22);
    ctx.fill();
    return;
  }

  // hachure / cross-hatch：零依赖干净斜线/交叉阴影填充（注意：调用方若后续需 stroke 外框必须重建外框路径，因 Canvas current path 不受 save/restore 保护）
  ctx.save();
  ctx.clip();
  ctx.setLineDash([]);
  // 极浅色（如 #e7f5ff）提高不透明度保证在白底清晰柔和可见
  const hatchAlpha = colorLuminance(fillColor) > 0.8 ? 0.92 : 0.62;
  ctx.strokeStyle = colorWithAlpha(fillColor, hatchAlpha);
  ctx.lineWidth = Math.max(1.5, Math.min(2.8, strokeWidth * 0.48));
  ctx.lineCap = "round";
  const step = Math.max(9, strokeWidth * 2.4);
  const { x, y, width, height } = bounds;
  const span = width + height;

  ctx.beginPath();
  for (let d = -height; d <= span; d += step) {
    ctx.moveTo(x + d, y);
    ctx.lineTo(x + d - height, y + height);
  }
  if (fillMode === "cross-hatch") {
    for (let d = -height; d <= span; d += step) {
      ctx.moveTo(x + d, y + height);
      ctx.lineTo(x + d - height, y);
    }
  }
  ctx.stroke();
  ctx.restore();
}

/** 绘制 8 种箭头端点样式（末端位于 `tip`，指向方向 `angle`）。 */
function drawArrowhead(
  ctx: CanvasRenderingContext2D,
  tip: Point,
  angle: number,
  head: Arrowhead,
  strokeWidth: number,
  color: string,
  canvasBgHex: string,
): void {
  if (head === "none") return;
  const size = Math.max(12, strokeWidth * 3.5);
  ctx.save();
  ctx.setLineDash([]);
  ctx.lineWidth = Math.max(1.8, strokeWidth);
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";

  const spread = Math.PI / 6.2;
  switch (head) {
    case "arrow": {
      ctx.beginPath();
      ctx.moveTo(tip.x - size * Math.cos(angle - spread), tip.y - size * Math.sin(angle - spread));
      ctx.lineTo(tip.x, tip.y);
      ctx.lineTo(tip.x - size * Math.cos(angle + spread), tip.y - size * Math.sin(angle + spread));
      ctx.stroke();
      break;
    }
    case "triangle":
    case "triangle-outline": {
      ctx.beginPath();
      ctx.moveTo(tip.x, tip.y);
      ctx.lineTo(tip.x - size * Math.cos(angle - spread), tip.y - size * Math.sin(angle - spread));
      ctx.lineTo(tip.x - size * Math.cos(angle + spread), tip.y - size * Math.sin(angle + spread));
      ctx.closePath();
      if (head === "triangle-outline") {
        ctx.fillStyle = canvasBgHex;
        ctx.fill();
        ctx.stroke();
      } else {
        ctx.fill();
      }
      break;
    }
    case "circle":
    case "circle-outline": {
      const r = Math.max(4.5, strokeWidth * 1.45);
      const cx = tip.x - Math.cos(angle) * r;
      const cy = tip.y - Math.sin(angle) * r;
      ctx.beginPath();
      ctx.arc(cx, cy, r, 0, Math.PI * 2);
      if (head === "circle-outline") {
        ctx.fillStyle = canvasBgHex;
        ctx.fill();
        ctx.stroke();
      } else {
        ctx.fill();
      }
      break;
    }
    case "diamond": {
      const halfLen = size * 0.52;
      const halfW = size * 0.34;
      const mid = { x: tip.x - Math.cos(angle) * halfLen, y: tip.y - Math.sin(angle) * halfLen };
      const back = {
        x: tip.x - Math.cos(angle) * halfLen * 2,
        y: tip.y - Math.sin(angle) * halfLen * 2,
      };
      const perpX = -Math.sin(angle) * halfW;
      const perpY = Math.cos(angle) * halfW;
      ctx.beginPath();
      ctx.moveTo(tip.x, tip.y);
      ctx.lineTo(mid.x + perpX, mid.y + perpY);
      ctx.lineTo(back.x, back.y);
      ctx.lineTo(mid.x - perpX, mid.y - perpY);
      ctx.closePath();
      ctx.fill();
      break;
    }
    case "bar": {
      const half = size * 0.45;
      const perpX = -Math.sin(angle) * half;
      const perpY = Math.cos(angle) * half;
      ctx.beginPath();
      ctx.moveTo(tip.x - perpX, tip.y - perpY);
      ctx.lineTo(tip.x + perpX, tip.y + perpY);
      ctx.stroke();
      break;
    }
  }
  ctx.restore();
}

/** 绘制文字底衬颜色（同时感知字色与画布底色，避免深色画布出现刺眼白框）。 */
export function resolveTextPillPalette(
  inkHex: string,
  canvasBackground: CanvasBackground,
  customBg?: string,
): { bg: string; border: string } {
  const inkLum = colorLuminance(inkHex);
  const canvasIsDark =
    canvasBackground === "dark" || (customBg ? colorLuminance(customBg) < 0.35 : false);
  if (inkLum > 0.55) {
    return { bg: "rgba(20, 20, 24, 0.86)", border: "rgba(255, 255, 255, 0.16)" };
  }
  if (canvasIsDark && inkLum < 0.25) {
    return { bg: "rgba(248, 248, 250, 0.92)", border: "rgba(0, 0, 0, 0.14)" };
  }
  return { bg: "rgba(255, 255, 255, 0.92)", border: "rgba(0, 0, 0, 0.1)" };
}

/** 渲染隐私打码块（真实采样画布当前像素做马赛克像素化或高斯模糊，编辑态与导出完全一致）。 */
function drawRedactElement(ctx: CanvasRenderingContext2D, el: RedactElement): void {
  const local = getElementLocalBounds(el);
  const canvas = ctx.canvas;
  const matrix = ctx.getTransform();

  // 将当前局部包围盒四角投影到 backing-store 像素空间
  const corners = [
    new DOMPoint(local.x, local.y).matrixTransform(matrix),
    new DOMPoint(local.x + local.width, local.y).matrixTransform(matrix),
    new DOMPoint(local.x + local.width, local.y + local.height).matrixTransform(matrix),
    new DOMPoint(local.x, local.y + local.height).matrixTransform(matrix),
  ];
  const sx = Math.max(0, Math.floor(Math.min(...corners.map((c) => c.x))));
  const sy = Math.max(0, Math.floor(Math.min(...corners.map((c) => c.y))));
  const ex = Math.min(canvas.width, Math.ceil(Math.max(...corners.map((c) => c.x))));
  const ey = Math.min(canvas.height, Math.ceil(Math.max(...corners.map((c) => c.y))));
  const sw = ex - sx;
  const sh = ey - sy;

  const scratch = getScratchCanvas(false);
  if (!scratch || sw < 2 || sh < 2) {
    ctx.fillStyle = "rgba(113, 113, 122, 0.35)";
    ctx.fillRect(local.x, local.y, local.width, local.height);
    return;
  }

  scratch.width = sw;
  scratch.height = sh;
  const sctx = scratch.getContext("2d");
  if (!sctx) {
    scratch.width = 0;
    scratch.height = 0;
    return;
  }

  let small: HTMLCanvasElement | null = null;
  try {
    // 先把已绘制好的画面区域截到离屏画布
    sctx.clearRect(0, 0, sw, sh);
    sctx.drawImage(canvas, sx, sy, sw, sh, 0, 0, sw, sh);

    // 用当前局部矩形作裁切区，在屏幕像素空间回贴处理后的画面
    ctx.save();
    traceRoundedRect(ctx, local.x, local.y, local.width, local.height, 4);
    ctx.clip();
    ctx.setTransform(1, 0, 0, 1, 0, 0);

    if (el.mode === "blur") {
      const scaleX = Math.hypot(matrix.a, matrix.b) || 1;
      const radius = Math.max(2, Math.round(el.intensity * scaleX));
      ctx.filter = `blur(${radius}px)`;
      ctx.drawImage(scratch, sx, sy, sw, sh);
      ctx.filter = "none";
    } else {
      small = getScratchCanvas(true);
      const scaleX = Math.hypot(matrix.a, matrix.b) || 1;
      const blockPx = Math.max(4, Math.round(el.intensity * scaleX));
      const smallW = Math.max(1, Math.round(sw / blockPx));
      const smallH = Math.max(1, Math.round(sh / blockPx));
      if (small) {
        small.width = smallW;
        small.height = smallH;
        const smCtx = small.getContext("2d");
        if (smCtx) {
          smCtx.imageSmoothingEnabled = true;
          smCtx.clearRect(0, 0, smallW, smallH);
          smCtx.drawImage(scratch, 0, 0, sw, sh, 0, 0, smallW, smallH);
          ctx.imageSmoothingEnabled = false;
          ctx.drawImage(small, 0, 0, smallW, smallH, sx, sy, sw, sh);
          ctx.imageSmoothingEnabled = true;
        }
      }
    }
    ctx.restore();
  } finally {
    // 绘制完毕立即归零尺寸，避免模块级离屏画布长期占着大尺寸像素缓冲。
    scratch.width = 0;
    scratch.height = 0;
    if (small) {
      small.width = 0;
      small.height = 0;
    }
  }
}

/** 绘制聚光灯联合遮罩层（多块聚光灯通过 evenodd 合并挖空，不互相叠加变黑）。 */
export function drawSpotlightOverlay(
  ctx: CanvasRenderingContext2D,
  spotlights: readonly SpotlightElement[],
  coverBounds: Bounds,
  dimmedIds?: ReadonlySet<string>,
): void {
  if (spotlights.length === 0) return;
  let maxDim = 0;
  for (const s of spotlights) {
    const dim = s.dimOpacity * (dimmedIds?.has(s.id) ? 0.28 : 1);
    if (dim > maxDim) maxDim = dim;
  }

  ctx.save();
  const usePath2d = typeof Path2D !== "undefined" && typeof DOMMatrix !== "undefined";
  if (usePath2d) {
    const maskPath = new Path2D();
    maskPath.rect(coverBounds.x, coverBounds.y, coverBounds.width, coverBounds.height);
    for (const s of spotlights) {
      const local = getElementLocalBounds(s);
      const center = getBoundsCenter(local);
      const hole = new Path2D();
      if (s.shape === "ellipse") {
        hole.ellipse(0, 0, local.width / 2, local.height / 2, 0, 0, Math.PI * 2);
      } else {
        const r =
          s.cornerStyle === "sharp" ? 0 : Math.min(12, local.width * 0.12, local.height * 0.12);
        hole.roundRect(-local.width / 2, -local.height / 2, local.width, local.height, r);
      }
      const m = new DOMMatrix().translate(center.x, center.y).rotate((s.rotation * 180) / Math.PI);
      maskPath.addPath(hole, m);
    }
    ctx.fillStyle = `rgba(9, 9, 11, ${maxDim})`;
    ctx.fill(maskPath, "evenodd");
  } else {
    ctx.beginPath();
    ctx.rect(coverBounds.x, coverBounds.y, coverBounds.width, coverBounds.height);
    for (const s of spotlights) {
      const local = getElementLocalBounds(s);
      const center = getBoundsCenter(local);
      if (s.shape === "ellipse") {
        ctx.moveTo(center.x + local.width / 2, center.y);
        ctx.ellipse(
          center.x,
          center.y,
          local.width / 2,
          local.height / 2,
          s.rotation,
          0,
          Math.PI * 2,
        );
      } else {
        ctx.rect(local.x, local.y, local.width, local.height);
      }
    }
    ctx.fillStyle = `rgba(9, 9, 11, ${maxDim})`;
    ctx.fill("evenodd");
  }

  // 为每个聚光灯绘制一圈细微亮边，突出高亮窗口边缘
  for (const s of spotlights) {
    const local = getElementLocalBounds(s);
    const center = getBoundsCenter(local);
    ctx.save();
    if (s.rotation) {
      ctx.translate(center.x, center.y);
      ctx.rotate(s.rotation);
      ctx.translate(-center.x, -center.y);
    }
    ctx.globalAlpha = s.opacity * (dimmedIds?.has(s.id) ? 0.28 : 1);
    ctx.strokeStyle = "rgba(255, 255, 255, 0.82)";
    ctx.lineWidth = 2;
    if (s.shape === "ellipse") {
      ctx.beginPath();
      ctx.ellipse(center.x, center.y, local.width / 2, local.height / 2, 0, 0, Math.PI * 2);
      ctx.stroke();
    } else {
      const r =
        s.cornerStyle === "sharp" ? 0 : Math.min(12, local.width * 0.12, local.height * 0.12);
      traceRoundedRect(ctx, local.x, local.y, local.width, local.height, r);
      ctx.stroke();
    }
    ctx.restore();
  }
  ctx.restore();
}

export type ImageLookup = (src: string) => HTMLImageElement | null;

export function resolveCanvasBgHex(
  doc: Pick<SketchDocument, "background" | "backgroundColor">,
  hostDark = false,
): string {
  if (doc.backgroundColor && doc.background !== "transparent" && doc.background !== "auto") {
    return doc.backgroundColor;
  }
  if (doc.background === "dark") return "#18181b";
  if (doc.background === "auto" || doc.background === "transparent") {
    return hostDark ? "#141414" : "#fcfcfc";
  }
  return "#ffffff";
}

/** 统一解析盒型元素的语义/手选颜色（供 Canvas 与 SVG 渲染共用，保证深浅模式与风格预设一致）。 */
export function resolveBoxVisualColors(
  el: BoxShapeElement,
  isDark: boolean,
  preset: SketchStylePreset,
): { stroke: string; fill: string; text: string; subtext: string } {
  if (el.tone) {
    const tc = resolveToneColors(el.tone, isDark);
    let fill = tc.fill;
    if (el.fillMode === "hachure" || el.fillMode === "cross-hatch") {
      fill = colorWithAlpha(tc.stroke, isDark ? 0.34 : 0.26);
    } else if (el.fillMode === "translucent" && preset === "hand-drawn") {
      fill = colorWithAlpha(tc.stroke, isDark ? 0.28 : 0.22);
    } else if (el.fillMode === "translucent") {
      fill = colorWithAlpha(tc.fill, 0.82);
    }
    return {
      stroke: tc.stroke,
      fill,
      text: el.boundText?.color ?? tc.text,
      subtext: tc.subtext,
    };
  }
  const fillCol = resolveBoxFillColor(el);
  const fill =
    el.fillMode === "translucent"
      ? colorWithAlpha(fillCol, 0.22)
      : el.fillMode === "hachure" || el.fillMode === "cross-hatch"
        ? colorWithAlpha(fillCol, colorLuminance(fillCol) > 0.8 ? 0.88 : 0.55)
        : fillCol;
  const defaultInk =
    el.fillMode === "solid" ? (colorLuminance(fillCol) > 0.55 ? "#111111" : "#ffffff") : el.color;
  return {
    stroke: el.color,
    fill,
    text: el.boundText?.color ?? defaultInk,
    subtext: colorWithAlpha(el.boundText?.color ?? defaultInk, 0.72),
  };
}

export function resolveFrameVisualColors(
  el: FrameElement,
  isDark: boolean,
): { stroke: string; fill: string; title: string; badgeBg: string } {
  if (el.tone) {
    const tc = resolveToneColors(el.tone, isDark);
    return {
      stroke: tc.frameStroke,
      fill: tc.frameFill,
      title: tc.subtext,
      badgeBg: isDark ? "rgba(20, 20, 24, 0.78)" : "rgba(255, 255, 255, 0.86)",
    };
  }
  return {
    stroke: el.color,
    fill:
      el.fillColor && el.fillColor !== "transparent"
        ? el.fillColor
        : colorWithAlpha(el.color, 0.06),
    title: el.color,
    badgeBg: isDark ? "rgba(20, 20, 24, 0.78)" : "rgba(255, 255, 255, 0.86)",
  };
}

export function resolveLineVisualColor(el: LineElement, isDark: boolean): string {
  if (el.tone) return resolveToneColors(el.tone, isDark).edge;
  return el.color;
}

export function resolveTextVisualColor(el: TextElement, isDark: boolean): string {
  if (el.tone) return resolveToneColors(el.tone, isDark).text;
  return el.color;
}

export function resolveCalloutVisualColor(
  el: Pick<SketchElement & { kind: "callout" }, "color" | "tone">,
  isDark: boolean,
): string {
  if (el.tone) return resolveToneColors(el.tone, isDark).stroke;
  return el.color;
}

/** 渲染单个矢量元素到 Canvas 2D 上下文。 */
export function drawElement(
  ctx: CanvasRenderingContext2D,
  el: SketchElement,
  getImage: ImageLookup,
  options?: {
    dimmed?: boolean;
    elements?: readonly SketchElement[];
    canvasBackground?: CanvasBackground;
    canvasBgColor?: string;
    hideBoundText?: boolean;
    stylePreset?: SketchStylePreset;
    hostDark?: boolean;
  },
): void {
  if (el.kind === "spotlight") return; // 聚光灯由 renderDocument 联合渲染

  const local = getElementLocalBounds(el);
  const center = getBoundsCenter(local);
  const bgKind = options?.canvasBackground ?? "white";
  const hostDark = Boolean(options?.hostDark);
  const isDark = resolveCanvasDark(bgKind, options?.canvasBgColor, hostDark);
  const preset: SketchStylePreset = options?.stylePreset ?? "clean";
  const styleCfg = getSketchStyleConfig(preset);
  const bgHex = resolveCanvasBgHex(
    { background: bgKind, backgroundColor: options?.canvasBgColor },
    hostDark,
  );

  ctx.save();
  if (el.rotation) {
    ctx.translate(center.x, center.y);
    ctx.rotate(el.rotation);
    ctx.translate(-center.x, -center.y);
  }
  ctx.globalAlpha = el.opacity * (options?.dimmed ? 0.28 : 1);

  switch (el.kind) {
    case "stroke": {
      if (
        el.fillColor &&
        el.fillColor !== "transparent" &&
        el.fillMode &&
        el.fillMode !== "none" &&
        el.points.length >= 3
      ) {
        ctx.beginPath();
        ctx.moveTo(el.points[0][0], el.points[0][1]);
        for (let i = 1; i < el.points.length; i++) {
          ctx.lineTo(el.points[i][0], el.points[i][1]);
        }
        ctx.closePath();
        fillCurrentPath(ctx, local, el.fillMode, el.fillColor, el.size);
      }
      const { path2d } = getStrokeGeometry(el);
      if (path2d) {
        ctx.fillStyle = el.color;
        ctx.fill(path2d);
      }
      break;
    }
    case "frame": {
      const { x, y, width, height } = local;
      const fc = resolveFrameVisualColors(el, isDark);
      const r = el.cornerStyle === "sharp" ? 0 : Math.min(14, width * 0.1, height * 0.1);
      if (preset !== "clean") {
        traceRoundedRect(ctx, x, y, width, height, r);
        ctx.fillStyle = fc.fill;
        ctx.fill();
        const roughFrame = buildRoughBoxPaths({
          id: el.id,
          seed: el.seed,
          shape: "rect",
          bounds: local,
          strokeColor: fc.stroke,
          fillColor: "transparent",
          fillMode: "none",
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          cornerStyle: el.cornerStyle,
          preset,
        });
        renderRoughPathsToCanvas(ctx, roughFrame, el.strokeStyle, el.strokeWidth);
      } else {
        traceRoundedRect(ctx, x, y, width, height, r);
        ctx.fillStyle = fc.fill;
        ctx.fill();
        ctx.lineWidth = el.strokeWidth;
        ctx.strokeStyle = fc.stroke;
        ctx.setLineDash(getStrokeDash(el.strokeStyle, el.strokeWidth));
        ctx.stroke();
        ctx.setLineDash([]);
      }
      if (el.title?.trim() && !options?.hideBoundText) {
        const fs = 13;
        const family = styleCfg.defaultFont;
        ctx.font = `600 ${fs}px ${resolveFontFamily(family)}`;
        ctx.fillStyle = fc.title;
        ctx.textAlign = "left";
        ctx.textBaseline = "top";
        ctx.fillText(el.title.trim(), x + 14, y + 10);
      }
      break;
    }
    case "box": {
      const { x, y, width, height } = local;
      const vc = resolveBoxVisualColors(el, isDark, preset);

      if (preset !== "clean") {
        const roughBox = buildRoughBoxPaths({
          id: el.id,
          seed: el.seed,
          shape: el.shape,
          bounds: local,
          strokeColor: vc.stroke,
          fillColor: vc.fill,
          fillMode: el.fillMode,
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          cornerStyle: el.cornerStyle,
          preset,
        });
        renderRoughPathsToCanvas(ctx, roughBox, el.strokeStyle, el.strokeWidth);
      } else {
        ctx.lineWidth = Math.max(1, el.strokeWidth * styleCfg.strokeWidthScale);
        ctx.strokeStyle = vc.stroke;
        ctx.lineJoin = el.cornerStyle === "sharp" ? "miter" : "round";
        ctx.lineCap = "round";
        ctx.setLineDash(getStrokeDash(el.strokeStyle, el.strokeWidth));

        const traceBox = () => {
          if (el.shape === "ellipse") {
            ctx.beginPath();
            ctx.ellipse(x + width / 2, y + height / 2, width / 2, height / 2, 0, 0, Math.PI * 2);
          } else if (el.shape === "diamond") {
            ctx.beginPath();
            ctx.moveTo(x + width / 2, y);
            ctx.lineTo(x + width, y + height / 2);
            ctx.lineTo(x + width / 2, y + height);
            ctx.lineTo(x, y + height / 2);
            ctx.closePath();
          } else if (el.shape === "pill") {
            traceRoundedRect(ctx, x, y, width, height, Math.min(width, height) / 2);
          } else {
            const radius =
              el.cornerStyle === "sharp"
                ? 0
                : Math.min(styleCfg.cornerRadius, width * 0.14, height * 0.14);
            traceRoundedRect(ctx, x, y, width, height, radius);
          }
        };

        if (el.shape === "cylinder" && typeof Path2D !== "undefined") {
          const { bodyPath, topCapArcPath } = buildCylinderPaths(local);
          const body2d = new Path2D(bodyPath);
          const cap2d = new Path2D(topCapArcPath);
          if (el.fillMode !== "none" && vc.fill !== "transparent") {
            ctx.fillStyle = vc.fill;
            ctx.fill(body2d);
          }
          ctx.stroke(body2d);
          ctx.stroke(cap2d);
        } else {
          traceBox();
          if (el.tone) {
            if (el.fillMode === "hachure" || el.fillMode === "cross-hatch") {
              fillCurrentPath(ctx, local, el.fillMode, vc.fill, el.strokeWidth);
              traceBox();
            } else if (el.fillMode !== "none") {
              ctx.fillStyle = vc.fill;
              ctx.fill();
            }
          } else {
            fillCurrentPath(ctx, local, el.fillMode, resolveBoxFillColor(el), el.strokeWidth);
            if (el.fillMode === "hachure" || el.fillMode === "cross-hatch") {
              traceBox();
            }
          }
          ctx.stroke();
        }
      }

      const mainText = el.boundText?.text.trim() ?? "";
      const subText = el.sublabel?.trim() ?? "";
      if ((mainText || subText) && !options?.hideBoundText) {
        const bt = el.boundText;
        const fs = bt?.fontSize ?? 16;
        const family = bt?.fontFamily ?? styleCfg.defaultFont;
        const align: TextAlign = bt?.align ?? "center";
        const padX = Math.max(10, el.strokeWidth + 8);
        const usableW =
          el.shape === "diamond" ? width * 0.62 : el.shape === "ellipse" ? width * 0.74 : width;
        const maxW = Math.max(fs, usableW - padX * 2);
        const mainLaid = mainText ? layoutTextLines(mainText, fs, family, maxW) : null;
        const subFs = Math.max(11, Math.round(fs * 0.78));
        const subLaid = subText ? layoutTextLines(subText, subFs, family, maxW, 400) : null;
        const mainH = mainLaid ? mainLaid.lines.length * mainLaid.lineHeight : 0;
        const subGap = mainLaid && subLaid ? 4 : 0;
        const subH = subLaid ? subLaid.lines.length * subLaid.lineHeight : 0;
        const totalH = mainH + subGap + subH;
        const cylOffset =
          el.shape === "cylinder" ? Math.min(18, height * 0.16, width * 0.18) * 0.45 : 0;
        const startY = y + cylOffset + (height - cylOffset - totalH) / 2;

        ctx.setLineDash([]);
        ctx.textAlign = align;
        ctx.textBaseline = "top";
        const textX =
          align === "left" ? x + padX : align === "right" ? x + width - padX : x + width / 2;

        if (mainLaid) {
          ctx.fillStyle = vc.text;
          ctx.font = `500 ${fs}px ${resolveFontFamily(family)}`;
          for (let i = 0; i < mainLaid.lines.length; i++) {
            ctx.fillText(mainLaid.lines[i], textX, startY + i * mainLaid.lineHeight + fs * 0.12);
          }
        }
        if (subLaid) {
          ctx.fillStyle = vc.subtext;
          ctx.font = `400 ${subFs}px ${resolveFontFamily(family)}`;
          const subStartY = startY + mainH + subGap;
          for (let i = 0; i < subLaid.lines.length; i++) {
            ctx.fillText(
              subLaid.lines[i],
              textX,
              subStartY + i * subLaid.lineHeight + subFs * 0.12,
            );
          }
        }
      }
      break;
    }
    case "line": {
      const { controlPoints, pathPoints } = getLineRenderPoints(el, options?.elements);
      const arrowType = el.arrowType ?? "sharp";
      const heads = getLineArrowheads(el);
      if (pathPoints.length < 2) break;
      const lineColor = resolveLineVisualColor(el, isDark);

      if (preset !== "clean") {
        let d: string;
        if (arrowType === "curved" && controlPoints.length >= 3) {
          d = buildCurvedSvgPath(controlPoints);
        } else if (arrowType === "elbow" && pathPoints.length >= 3) {
          d = buildElbowSvgPath(pathPoints);
        } else {
          d = pathPoints
            .map((pt, idx) => `${idx === 0 ? "M" : "L"} ${pt.x.toFixed(2)} ${pt.y.toFixed(2)}`)
            .join(" ");
        }
        const roughLine = buildRoughStrokePath({
          id: el.id,
          seed: el.seed,
          d,
          strokeColor: lineColor,
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          preset,
        });
        renderRoughPathsToCanvas(ctx, roughLine, el.strokeStyle, el.strokeWidth);
      } else {
        ctx.lineWidth = Math.max(1, el.strokeWidth * styleCfg.strokeWidthScale);
        ctx.strokeStyle = lineColor;
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.setLineDash(getStrokeDash(el.strokeStyle, el.strokeWidth));

        ctx.beginPath();
        if (arrowType === "curved" && controlPoints.length >= 3) {
          ctx.moveTo(controlPoints[0].x, controlPoints[0].y);
          for (let i = 1; i < controlPoints.length - 1; i++) {
            const midX = (controlPoints[i].x + controlPoints[i + 1].x) / 2;
            const midY = (controlPoints[i].y + controlPoints[i + 1].y) / 2;
            ctx.quadraticCurveTo(controlPoints[i].x, controlPoints[i].y, midX, midY);
          }
          const last = controlPoints[controlPoints.length - 1];
          ctx.lineTo(last.x, last.y);
        } else if (arrowType === "elbow" && pathPoints.length >= 3) {
          ctx.moveTo(pathPoints[0].x, pathPoints[0].y);
          for (let i = 1; i < pathPoints.length - 1; i++) {
            const prev = pathPoints[i - 1];
            const curr = pathPoints[i];
            const next = pathPoints[i + 1];
            const r = Math.min(
              10,
              Math.hypot(curr.x - prev.x, curr.y - prev.y) / 2,
              Math.hypot(next.x - curr.x, next.y - curr.y) / 2,
            );
            ctx.arcTo(curr.x, curr.y, next.x, next.y, r);
          }
          const last = pathPoints[pathPoints.length - 1];
          ctx.lineTo(last.x, last.y);
        } else {
          ctx.moveTo(pathPoints[0].x, pathPoints[0].y);
          for (let i = 1; i < pathPoints.length; i++) {
            ctx.lineTo(pathPoints[i].x, pathPoints[i].y);
          }
        }
        ctx.stroke();
      }

      const p0 = pathPoints[0];
      const p1 = pathPoints[1];
      const pLast = pathPoints[pathPoints.length - 1];
      const pPrev = pathPoints[pathPoints.length - 2];
      if (heads.start !== "none" && Math.hypot(p0.x - p1.x, p0.y - p1.y) > 1) {
        const startAngle = Math.atan2(p0.y - p1.y, p0.x - p1.x);
        drawArrowhead(ctx, p0, startAngle, heads.start, el.strokeWidth, lineColor, bgHex);
      }
      if (heads.end !== "none" && Math.hypot(pLast.x - pPrev.x, pLast.y - pPrev.y) > 1) {
        const endAngle = Math.atan2(pLast.y - pPrev.y, pLast.x - pPrev.x);
        drawArrowhead(ctx, pLast, endAngle, heads.end, el.strokeWidth, lineColor, bgHex);
      }

      if (el.label?.text.trim() && !options?.hideBoundText) {
        const mid = getLineLabelCenter(el, pathPoints);
        const fs = el.label.fontSize ?? 13;
        const family = el.label.fontFamily ?? styleCfg.defaultFont;
        const laid = layoutTextLines(el.label.text, fs, family);
        const padX = 8;
        const padY = 4;
        const boxW = laid.maxLineWidth + padX * 2;
        const boxH = laid.lines.length * laid.lineHeight + padY * 2;
        ctx.setLineDash([]);
        traceRoundedRect(ctx, mid.x - boxW / 2, mid.y - boxH / 2, boxW, boxH, 6);
        ctx.fillStyle = bgHex;
        ctx.fill();
        ctx.fillStyle = el.label.color ?? lineColor;
        ctx.font = `500 ${fs}px ${resolveFontFamily(family)}`;
        ctx.textAlign = "center";
        ctx.textBaseline = "top";
        const startY = mid.y - (laid.lines.length * laid.lineHeight) / 2;
        for (let i = 0; i < laid.lines.length; i++) {
          ctx.fillText(laid.lines[i], mid.x, startY + i * laid.lineHeight + fs * 0.12);
        }
      }
      break;
    }
    case "callout": {
      const cColor = resolveCalloutVisualColor(el, isDark);
      if (el.pointer) {
        const dx = el.pointer.x - el.x;
        const dy = el.pointer.y - el.y;
        const dist = Math.hypot(dx, dy);
        if (dist > el.radius + 4) {
          const angle = Math.atan2(dy, dx);
          const startX = el.x + Math.cos(angle) * (el.radius + 1);
          const startY = el.y + Math.sin(angle) * (el.radius + 1);
          const sw = Math.max(2.5, el.radius * 0.14);
          ctx.beginPath();
          ctx.moveTo(startX, startY);
          ctx.lineTo(el.pointer.x, el.pointer.y);
          ctx.strokeStyle = cColor;
          ctx.lineWidth = sw;
          ctx.lineCap = "round";
          ctx.stroke();
          drawArrowhead(ctx, el.pointer, angle, "triangle", sw, cColor, bgHex);
        }
      }

      const light = colorLuminance(cColor) > 0.6;
      ctx.beginPath();
      ctx.arc(el.x, el.y, el.radius, 0, Math.PI * 2);
      ctx.fillStyle = cColor;
      ctx.fill();
      ctx.lineWidth = Math.max(2, el.radius * 0.14);
      ctx.strokeStyle = light ? "rgba(0,0,0,0.22)" : "rgba(255,255,255,0.92)";
      ctx.stroke();

      ctx.fillStyle = light ? "#111111" : "#ffffff";
      ctx.font = `600 ${Math.round(el.radius * 1.05)}px ${resolveFontFamily("sans")}`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(String(el.number), el.x, el.y + el.radius * 0.05);
      break;
    }
    case "text": {
      const textColor = resolveTextVisualColor(el, isDark);
      const family = el.fontFamily ?? styleCfg.defaultFont;
      const measured = measureTextBounds({ ...el, fontFamily: family });
      const align: TextAlign = el.align ?? "left";
      if (el.pill) {
        const pill = resolveTextPillPalette(textColor, bgKind, options?.canvasBgColor);
        traceRoundedRect(
          ctx,
          measured.bounds.x,
          measured.bounds.y,
          measured.bounds.width,
          measured.bounds.height,
          Math.min(10, el.fontSize * 0.34),
        );
        ctx.fillStyle = pill.bg;
        ctx.fill();
        ctx.lineWidth = 1.5;
        ctx.strokeStyle = pill.border;
        ctx.stroke();
      }
      ctx.font = `500 ${el.fontSize}px ${resolveFontFamily(family)}`;
      ctx.fillStyle = textColor;
      ctx.textAlign = align;
      ctx.textBaseline = "top";
      const anchorX =
        align === "center"
          ? el.x + measured.contentWidth / 2
          : align === "right"
            ? el.x + measured.contentWidth
            : el.x;
      for (let i = 0; i < measured.lines.length; i++) {
        ctx.fillText(
          measured.lines[i],
          anchorX,
          el.y + i * measured.lineHeight + el.fontSize * 0.12,
        );
      }
      break;
    }
    case "image": {
      const img = getImage(el.src);
      if (img?.complete && img.naturalWidth > 0) {
        if (el.crop) {
          ctx.drawImage(
            img,
            el.crop.x,
            el.crop.y,
            el.crop.width,
            el.crop.height,
            el.x,
            el.y,
            el.width,
            el.height,
          );
        } else {
          ctx.drawImage(img, el.x, el.y, el.width, el.height);
        }
      } else {
        ctx.fillStyle = "rgba(128,128,128,0.12)";
        ctx.fillRect(el.x, el.y, el.width, el.height);
      }
      break;
    }
    case "redact": {
      drawRedactElement(ctx, el);
      break;
    }
  }
  ctx.restore();
}

/** 渲染整份文档的背景层与全部矢量元素；`renderBounds` 指定需要铺满背景/网格/聚光灯的逻辑区域。 */
export function renderDocument(
  ctx: CanvasRenderingContext2D,
  doc: SketchDocument,
  getImage: ImageLookup,
  options?: {
    forExport?: boolean;
    includeBackground?: boolean;
    hiddenIds?: ReadonlySet<string>;
    hiddenBoundTextIds?: ReadonlySet<string>;
    dimmedIds?: ReadonlySet<string>;
    renderBounds?: Bounds;
    showGrid?: boolean;
    onlyIds?: ReadonlySet<string>;
    stylePreset?: SketchStylePreset;
    hostDark?: boolean;
  },
): void {
  const bounds: Bounds = options?.renderBounds ?? {
    x: 0,
    y: 0,
    width: doc.width,
    height: doc.height,
  };
  const forExport = Boolean(options?.forExport);
  const includeBackground = options?.includeBackground ?? true;
  const hostDark = Boolean(options?.hostDark);
  const effectiveStyle: SketchStylePreset = options?.stylePreset ?? doc.style ?? "hand-drawn";
  const bgHex = resolveCanvasBgHex(doc, hostDark);
  const bgDark = resolveCanvasDark(doc.background, doc.backgroundColor, hostDark);

  ctx.save();

  // 1. 背景色与网格层
  if (includeBackground) {
    if (!doc.backgroundImage) {
      if (doc.background === "transparent") {
        if (!forExport) {
          const cell = 24;
          const startX = Math.floor(bounds.x / cell) * cell;
          const startY = Math.floor(bounds.y / cell) * cell;
          ctx.fillStyle = "#ffffff";
          ctx.fillRect(bounds.x, bounds.y, bounds.width, bounds.height);
          ctx.fillStyle = "#ececee";
          for (let y = startY; y < bounds.y + bounds.height; y += cell) {
            for (let x = startX; x < bounds.x + bounds.width; x += cell) {
              if (((Math.round(x / cell) + Math.round(y / cell)) & 1) === 1) {
                ctx.fillRect(x, y, cell, cell);
              }
            }
          }
        }
      } else {
        ctx.fillStyle = bgHex;
        ctx.fillRect(bounds.x, bounds.y, bounds.width, bounds.height);
      }
    } else {
      // 有底图时外扩区域填底色（除非 transparent），底图自身绘制在 (0, 0, doc.width, doc.height)
      if (doc.background !== "transparent") {
        ctx.fillStyle = bgHex;
        ctx.fillRect(bounds.x, bounds.y, bounds.width, bounds.height);
      }
      const bgImg = getImage(doc.backgroundImage.src);
      if (bgImg?.complete && bgImg.naturalWidth > 0) {
        ctx.save();
        ctx.translate(doc.width / 2, doc.height / 2);
        ctx.rotate((doc.backgroundImage.rotate * Math.PI) / 180);
        const swapped = doc.backgroundImage.rotate === 90 || doc.backgroundImage.rotate === 270;
        const drawW = swapped ? doc.height : doc.width;
        const drawH = swapped ? doc.width : doc.height;
        const crop = doc.backgroundImage.crop;
        if (crop) {
          ctx.drawImage(
            bgImg,
            crop.x,
            crop.y,
            crop.width,
            crop.height,
            -drawW / 2,
            -drawH / 2,
            drawW,
            drawH,
          );
        } else {
          ctx.drawImage(bgImg, -drawW / 2, -drawH / 2, drawW, drawH);
        }
        ctx.restore();
      }
    }

    // 编辑态网格（清晰高对比点阵 + 浅深色自适应）
    const shouldDrawGrid = !forExport && (options?.showGrid || doc.background === "grid");
    if (shouldDrawGrid) {
      const step = 20;
      const startX = Math.floor(bounds.x / step) * step;
      const startY = Math.floor(bounds.y / step) * step;
      const endX = bounds.x + bounds.width;
      const endY = bounds.y + bounds.height;
      // 过密时自动跳步，保持大范围缩放帧率稳定
      const maxDots = 12000;
      const cols = Math.ceil((endX - startX) / step);
      const rows = Math.ceil((endY - startY) / step);
      const stride = cols * rows > maxDots ? Math.ceil(Math.sqrt((cols * rows) / maxDots)) : 1;
      const effStep = step * stride;
      ctx.fillStyle = bgDark ? "rgba(255, 255, 255, 0.2)" : "rgba(23, 23, 23, 0.22)";
      for (let y = Math.floor(bounds.y / effStep) * effStep; y <= endY; y += effStep) {
        for (let x = Math.floor(bounds.x / effStep) * effStep; x <= endX; x += effStep) {
          ctx.fillRect(x - 0.85, y - 0.85, 1.7, 1.7);
        }
      }
    }
  }

  // 2. 矢量元素层（遇到首个 spotlight 时联合渲染全部 spotlight，使后画的标注亮在聚光灯之上）
  const visibleElements = doc.elements.filter((el) => {
    if (options?.hiddenIds?.has(el.id)) return false;
    if (options?.onlyIds && !options.onlyIds.has(el.id)) return false;
    return true;
  });
  const spotlights = visibleElements.filter(
    (el): el is SpotlightElement => el.kind === "spotlight",
  );
  let spotlightRendered = false;

  for (const el of visibleElements) {
    if (el.kind === "spotlight") {
      if (!spotlightRendered) {
        drawSpotlightOverlay(ctx, spotlights, bounds, options?.dimmedIds);
        spotlightRendered = true;
      }
      continue;
    }
    drawElement(ctx, el, getImage, {
      dimmed: Boolean(options?.dimmedIds?.has(el.id)),
      elements: doc.elements,
      canvasBackground: doc.background,
      canvasBgColor: doc.backgroundColor,
      hideBoundText: Boolean(options?.hiddenBoundTextIds?.has(el.id)),
      stylePreset: effectiveStyle,
      hostDark,
    });
  }

  ctx.restore();
}

/** 异步加载并解码图片，供画布缓存和导出前确保所有图片就绪。 */
export function loadHtmlImage(src: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    if (!src.startsWith("data:") && !src.startsWith("blob:")) {
      img.crossOrigin = "anonymous";
    }
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error(`Failed to load image: ${src.slice(0, 80)}`));
    img.src = src;
  });
}

/** 角度吸附（按住 Shift 时吸附到 step 弧度的整数倍）。 */
export function snapAngle(angle: number, step = Math.PI / 12): number {
  return Math.round(angle / step) * step;
}

/** 约束线段端点到 45° 步进方向（Shift 绘制直线/箭头）。 */
export function constrainLineEnd(start: Point, end: Point): Point {
  const dx = end.x - start.x;
  const dy = end.y - start.y;
  const len = Math.hypot(dx, dy);
  if (len === 0) return end;
  const snapped = Math.round(Math.atan2(dy, dx) / (Math.PI / 4)) * (Math.PI / 4);
  return {
    x: start.x + Math.cos(snapped) * len,
    y: start.y + Math.sin(snapped) * len,
  };
}
