// 画板几何引擎、perfect-freehand 笔触轮廓、命中检测、元素变换与 Canvas 2D 渲染/导出。
// 编辑预览与最终 PNG 导出共用 `renderDocument`，保证严格所见即所得。

import { getStroke } from "perfect-freehand";
import { readDocumentFontSans } from "@/lib/fonts";
import type {
  Bounds,
  FreehandElement,
  Point,
  SketchDocument,
  SketchElement,
  StrokePoint,
  TextElement,
} from "./types";

function textFontFamily(): string {
  return readDocumentFontSans();
}
export const TEXT_LINE_HEIGHT_RATIO = 1.32;
const TEXT_PILL_PAD_X = 0.42;
const TEXT_PILL_PAD_Y = 0.22;

/** 供高频渲染与命中检测复用的离屏测量 context。 */
let measureCtx: CanvasRenderingContext2D | null = null;
function getMeasureCtx(): CanvasRenderingContext2D | null {
  if (measureCtx) return measureCtx;
  if (typeof document === "undefined") return null;
  const canvas = document.createElement("canvas");
  measureCtx = canvas.getContext("2d");
  return measureCtx;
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

function getStrokeGeometry(el: FreehandElement): {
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

/** 测量多行文字的逻辑包围盒。在无 DOM 环境（Node 单测）下按字符宽度近似估算。 */
export function measureTextBounds(
  el: Pick<TextElement, "x" | "y" | "text" | "fontSize" | "pill">,
): {
  bounds: Bounds;
  lines: string[];
  lineHeight: number;
  padX: number;
  padY: number;
} {
  const lines = (el.text || " ").split(/\r?\n/);
  const lineHeight = el.fontSize * TEXT_LINE_HEIGHT_RATIO;
  const ctx = getMeasureCtx();
  let maxWidth = el.fontSize * 0.6;
  if (ctx) {
    ctx.font = `500 ${el.fontSize}px ${textFontFamily()}`;
    for (const line of lines) {
      const w = ctx.measureText(line || " ").width;
      if (w > maxWidth) maxWidth = w;
    }
  } else {
    for (const line of lines) {
      const w = Math.max(1, [...line].length) * el.fontSize * 0.62;
      if (w > maxWidth) maxWidth = w;
    }
  }
  const padX = el.pill ? el.fontSize * TEXT_PILL_PAD_X : 0;
  const padY = el.pill ? el.fontSize * TEXT_PILL_PAD_Y : 0;
  const contentHeight = lines.length * lineHeight;
  return {
    lines,
    lineHeight,
    padX,
    padY,
    bounds: {
      x: el.x - padX,
      y: el.y - padY,
      width: maxWidth + padX * 2,
      height: contentHeight + padY * 2,
    },
  };
}

/** 计算单个元素在未旋转局部坐标系下的轴对齐包围盒。 */
export function getElementLocalBounds(el: SketchElement): Bounds {
  switch (el.kind) {
    case "stroke":
      return getStrokeGeometry(el).bounds;
    case "box":
      return {
        x: Math.min(el.x, el.x + el.width),
        y: Math.min(el.y, el.y + el.height),
        width: Math.max(1, Math.abs(el.width)),
        height: Math.max(1, Math.abs(el.height)),
      };
    case "line": {
      const minX = Math.min(el.x1, el.x2);
      const minY = Math.min(el.y1, el.y2);
      return {
        x: minX,
        y: minY,
        width: Math.max(1, Math.abs(el.x2 - el.x1)),
        height: Math.max(1, Math.abs(el.y2 - el.y1)),
      };
    }
    case "callout":
      return {
        x: el.x - el.radius,
        y: el.y - el.radius,
        width: el.radius * 2,
        height: el.radius * 2,
      };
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

/** 点到线段的最短距离。 */
export function distanceToSegment(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lenSq = dx * dx + dy * dy;
  if (lenSq === 0) return Math.hypot(p.x - a.x, p.y - a.y);
  const t = Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lenSq));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/** 判断画布点是否命中元素；`tolerance` 按画布坐标给容差（通常由视图缩放换算）。 */
export function hitTestElement(el: SketchElement, point: Point, tolerance = 10): boolean {
  const local = getElementLocalBounds(el);
  const center = getBoundsCenter(local);
  const p = el.rotation ? rotatePoint(point, center, -el.rotation) : point;

  // 先做快速包围盒裁剪
  const pad = tolerance + (el.kind === "box" || el.kind === "line" ? el.strokeWidth : 0);
  if (
    p.x < local.x - pad ||
    p.x > local.x + local.width + pad ||
    p.y < local.y - pad ||
    p.y > local.y + local.height + pad
  ) {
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
      return false;
    }
    case "box": {
      const halfStroke = Math.max(tolerance, el.strokeWidth / 2);
      if (el.shape === "ellipse") {
        const rx = Math.max(1, local.width / 2);
        const ry = Math.max(1, local.height / 2);
        const nx = (p.x - center.x) / rx;
        const ny = (p.y - center.y) / ry;
        const dist = Math.hypot(nx, ny);
        if (el.fillMode !== "none") return dist <= 1 + halfStroke / Math.min(rx, ry);
        const rxOut = rx + halfStroke;
        const ryOut = ry + halfStroke;
        const rxIn = Math.max(0.1, rx - halfStroke);
        const ryIn = Math.max(0.1, ry - halfStroke);
        const out = Math.hypot((p.x - center.x) / rxOut, (p.y - center.y) / ryOut);
        const inner = Math.hypot((p.x - center.x) / rxIn, (p.y - center.y) / ryIn);
        return out <= 1 && (rx <= halfStroke || ry <= halfStroke || inner >= 1);
      }
      // rect
      if (el.fillMode !== "none") return true;
      const onLeft = Math.abs(p.x - local.x) <= halfStroke;
      const onRight = Math.abs(p.x - (local.x + local.width)) <= halfStroke;
      const onTop = Math.abs(p.y - local.y) <= halfStroke;
      const onBottom = Math.abs(p.y - (local.y + local.height)) <= halfStroke;
      return onLeft || onRight || onTop || onBottom;
    }
    case "line": {
      const thresh = Math.max(tolerance, el.strokeWidth * 0.8 + 4);
      return distanceToSegment(p, { x: el.x1, y: el.y1 }, { x: el.x2, y: el.y2 }) <= thresh;
    }
    case "callout":
      return Math.hypot(p.x - el.x, p.y - el.y) <= el.radius + tolerance * 0.5;
    case "text":
    case "image":
      return true;
  }
}

/** 橡皮擦轨迹线段与元素的相交判定（线段采样检测，轻量且不漏擦细线）。 */
export function segmentHitsElement(
  el: SketchElement,
  a: Point,
  b: Point,
  eraserRadius: number,
): boolean {
  const dist = Math.hypot(b.x - a.x, b.y - a.y);
  const step = Math.max(4, eraserRadius * 0.5);
  const steps = Math.max(1, Math.ceil(dist / step));
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    const sample = { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
    if (hitTestElement(el, sample, eraserRadius)) return true;
  }
  return false;
}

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
    case "callout":
    case "text":
    case "image":
      return { ...el, x: el.x + dx, y: el.y + dy };
    case "line":
      return { ...el, x1: el.x1 + dx, y1: el.y1 + dy, x2: el.x2 + dx, y2: el.y2 + dy };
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
      const p1 = rotPt(el.x1, el.y1);
      const p2 = rotPt(el.x2, el.y2);
      return { ...el, x1: p1.x, y1: p1.y, x2: p2.x, y2: p2.y };
    }
    case "callout": {
      const c = rotPt(el.x, el.y);
      return { ...el, x: c.x, y: c.y };
    }
    case "box": {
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
      // 文字跟随旋转后的目标中心并保持正向可读与可编辑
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
export function resizeElementInBounds(el: SketchElement, from: Bounds, to: Bounds): SketchElement {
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
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        width: Math.max(4, el.width * sx),
        height: Math.max(4, el.height * sy),
      };
    case "line":
      return {
        ...el,
        x1: mapX(el.x1),
        y1: mapY(el.y1),
        x2: mapX(el.x2),
        y2: mapY(el.y2),
      };
    case "callout":
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        radius: Math.max(12, Math.min(80, el.radius * scaleAvg)),
      };
    case "text":
      return {
        ...el,
        x: mapX(el.x),
        y: mapY(el.y),
        fontSize: Math.max(12, Math.min(140, Math.round(el.fontSize * scaleAvg))),
      };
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
function traceRoundedRect(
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

export type ImageLookup = (src: string) => HTMLImageElement | null;

/** 渲染单个矢量元素到 Canvas 2D 上下文。 */
export function drawElement(
  ctx: CanvasRenderingContext2D,
  el: SketchElement,
  getImage: ImageLookup,
  dimmed = false,
): void {
  const local = getElementLocalBounds(el);
  const center = getBoundsCenter(local);

  ctx.save();
  if (el.rotation) {
    ctx.translate(center.x, center.y);
    ctx.rotate(el.rotation);
    ctx.translate(-center.x, -center.y);
  }
  ctx.globalAlpha = el.opacity * (dimmed ? 0.28 : 1);

  switch (el.kind) {
    case "stroke": {
      const { path2d } = getStrokeGeometry(el);
      if (path2d) {
        ctx.fillStyle = el.color;
        ctx.fill(path2d);
      }
      break;
    }
    case "box": {
      const { x, y, width, height } = local;
      ctx.lineWidth = el.strokeWidth;
      ctx.strokeStyle = el.color;
      ctx.lineJoin = "round";
      ctx.lineCap = "round";
      ctx.setLineDash(
        el.strokeStyle === "dashed" ? [el.strokeWidth * 2.4, el.strokeWidth * 1.8] : [],
      );

      if (el.shape === "ellipse") {
        ctx.beginPath();
        ctx.ellipse(x + width / 2, y + height / 2, width / 2, height / 2, 0, 0, Math.PI * 2);
      } else {
        traceRoundedRect(ctx, x, y, width, height, Math.min(12, width * 0.12, height * 0.12));
      }
      if (el.fillMode === "solid") {
        ctx.fillStyle = el.color;
        ctx.fill();
      } else if (el.fillMode === "translucent") {
        ctx.fillStyle = colorWithAlpha(el.color, 0.16);
        ctx.fill();
      }
      ctx.stroke();
      break;
    }
    case "line": {
      ctx.lineWidth = el.strokeWidth;
      ctx.strokeStyle = el.color;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.setLineDash(
        el.strokeStyle === "dashed" ? [el.strokeWidth * 2.4, el.strokeWidth * 1.8] : [],
      );

      const angle = Math.atan2(el.y2 - el.y1, el.x2 - el.x1);
      const len = Math.hypot(el.x2 - el.x1, el.y2 - el.y1);
      const headLen = Math.min(Math.max(14, el.strokeWidth * 3.8), len * 0.55);

      ctx.beginPath();
      ctx.moveTo(el.x1, el.y1);
      if (el.shape === "arrow" && len > 2) {
        // 线段在箭头底部微收一点，避免圆头超出尖端
        ctx.lineTo(
          el.x2 - Math.cos(angle) * headLen * 0.65,
          el.y2 - Math.sin(angle) * headLen * 0.65,
        );
      } else {
        ctx.lineTo(el.x2, el.y2);
      }
      ctx.stroke();

      if (el.shape === "arrow" && len > 2) {
        ctx.setLineDash([]);
        const spread = Math.PI / 6.5;
        ctx.beginPath();
        ctx.moveTo(el.x2, el.y2);
        ctx.lineTo(
          el.x2 - headLen * Math.cos(angle - spread),
          el.y2 - headLen * Math.sin(angle - spread),
        );
        ctx.lineTo(
          el.x2 - headLen * Math.cos(angle + spread),
          el.y2 - headLen * Math.sin(angle + spread),
        );
        ctx.closePath();
        ctx.fillStyle = el.color;
        ctx.fill();
      }
      break;
    }
    case "callout": {
      const light = colorLuminance(el.color) > 0.6;
      ctx.beginPath();
      ctx.arc(el.x, el.y, el.radius, 0, Math.PI * 2);
      ctx.fillStyle = el.color;
      ctx.fill();
      ctx.lineWidth = Math.max(2, el.radius * 0.14);
      ctx.strokeStyle = light ? "rgba(0,0,0,0.22)" : "rgba(255,255,255,0.92)";
      ctx.stroke();

      ctx.fillStyle = light ? "#111111" : "#ffffff";
      ctx.font = `600 ${Math.round(el.radius * 1.1)}px ${textFontFamily()}`;
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(String(el.number), el.x, el.y + el.radius * 0.05);
      break;
    }
    case "text": {
      const measured = measureTextBounds(el);
      if (el.pill) {
        const isLightInk = colorLuminance(el.color) > 0.62;
        traceRoundedRect(
          ctx,
          measured.bounds.x,
          measured.bounds.y,
          measured.bounds.width,
          measured.bounds.height,
          Math.min(10, el.fontSize * 0.34),
        );
        ctx.fillStyle = isLightInk ? "rgba(20, 20, 22, 0.84)" : "rgba(255, 255, 255, 0.9)";
        ctx.fill();
        ctx.lineWidth = 1.5;
        ctx.strokeStyle = isLightInk ? "rgba(255, 255, 255, 0.16)" : "rgba(0, 0, 0, 0.1)";
        ctx.stroke();
      }
      ctx.font = `500 ${el.fontSize}px ${textFontFamily()}`;
      ctx.fillStyle = el.color;
      ctx.textAlign = "left";
      ctx.textBaseline = "top";
      for (let i = 0; i < measured.lines.length; i++) {
        ctx.fillText(measured.lines[i], el.x, el.y + i * measured.lineHeight + el.fontSize * 0.12);
      }
      break;
    }
    case "image": {
      const img = getImage(el.src);
      if (img?.complete && img.naturalWidth > 0) {
        ctx.drawImage(img, el.x, el.y, el.width, el.height);
      } else {
        ctx.fillStyle = "rgba(128,128,128,0.12)";
        ctx.fillRect(el.x, el.y, el.width, el.height);
      }
      break;
    }
  }
  ctx.restore();
}

/** 渲染整份文档；`forExport` 为 true 时不绘制编辑辅助网格和透明棋盘格。 */
export function renderDocument(
  ctx: CanvasRenderingContext2D,
  doc: SketchDocument,
  getImage: ImageLookup,
  options?: {
    forExport?: boolean;
    hiddenIds?: ReadonlySet<string>;
    dimmedIds?: ReadonlySet<string>;
  },
): void {
  const { width, height } = doc;
  const forExport = Boolean(options?.forExport);

  ctx.save();
  ctx.clearRect(0, 0, width, height);

  // 1. 背景层
  if (!doc.backgroundImage) {
    if (doc.background === "white" || (doc.background === "grid" && forExport)) {
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(0, 0, width, height);
    } else if (doc.background === "dark") {
      ctx.fillStyle = "#18181b";
      ctx.fillRect(0, 0, width, height);
    } else if (doc.background === "grid") {
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(0, 0, width, height);
      const step = 32;
      ctx.fillStyle = "rgba(23, 23, 23, 0.14)";
      for (let y = step; y < height; y += step) {
        for (let x = step; x < width; x += step) {
          ctx.beginPath();
          ctx.arc(x, y, 1.35, 0, Math.PI * 2);
          ctx.fill();
        }
      }
    } else if (doc.background === "transparent" && !forExport) {
      // 编辑态透明棋盘格，导出时保持真正透明通道
      const cell = 24;
      ctx.fillStyle = "#ffffff";
      ctx.fillRect(0, 0, width, height);
      ctx.fillStyle = "#ececee";
      for (let y = 0; y < height; y += cell) {
        for (let x = 0; x < width; x += cell) {
          if (((x / cell + y / cell) & 1) === 1) {
            ctx.fillRect(x, y, cell, cell);
          }
        }
      }
    }
  } else {
    // 有底图时先填底色，防止旋转或透明底图导出出现黑边（除非用户显式选了 transparent）
    if (doc.background !== "transparent") {
      ctx.fillStyle = doc.background === "dark" ? "#18181b" : "#ffffff";
      ctx.fillRect(0, 0, width, height);
    }
    const bgImg = getImage(doc.backgroundImage.src);
    if (bgImg?.complete && bgImg.naturalWidth > 0) {
      ctx.save();
      ctx.translate(width / 2, height / 2);
      ctx.rotate((doc.backgroundImage.rotate * Math.PI) / 180);
      const swapped = doc.backgroundImage.rotate === 90 || doc.backgroundImage.rotate === 270;
      const drawW = swapped ? height : width;
      const drawH = swapped ? width : height;
      ctx.drawImage(bgImg, -drawW / 2, -drawH / 2, drawW, drawH);
      ctx.restore();
    }
  }

  // 2. 矢量元素层
  for (const el of doc.elements) {
    if (options?.hiddenIds?.has(el.id)) continue;
    drawElement(ctx, el, getImage, Boolean(options?.dimmedIds?.has(el.id)));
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

/** 将文档渲染到离屏 Canvas 并导出 PNG Blob 与 Data URL。 */
export async function exportDocumentToPng(
  doc: SketchDocument,
  cache?: Map<string, HTMLImageElement>,
): Promise<{ blob: Blob; dataUrl: string; base64: string }> {
  const imageMap = new Map<string, HTMLImageElement>(cache);
  const srcs = new Set<string>();
  if (doc.backgroundImage) srcs.add(doc.backgroundImage.src);
  for (const el of doc.elements) {
    if (el.kind === "image") srcs.add(el.src);
  }
  await Promise.all(
    [...srcs].map(async (src) => {
      const existing = imageMap.get(src);
      if (existing?.complete && existing.naturalWidth > 0) return;
      const loaded = await loadHtmlImage(src);
      imageMap.set(src, loaded);
    }),
  );

  const canvas = document.createElement("canvas");
  canvas.width = doc.width;
  canvas.height = doc.height;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas 2D context unavailable");

  renderDocument(ctx, doc, (src) => imageMap.get(src) ?? null, { forExport: true });

  const dataUrl = canvas.toDataURL("image/png");
  const base64 = dataUrl.slice("data:image/png;base64,".length);
  const blob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("Failed to encode PNG"))), "image/png");
  });
  return { blob, dataUrl, base64 };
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
