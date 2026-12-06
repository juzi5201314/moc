// 基于 roughjs 的确定性手绘矢量生成引擎：
// 以无 DOM 依赖的 `rough.generator().toPaths(...)` 作为唯一几何事实源，
// 同时输出 Canvas 2D 绘制与纯矢量 SVG `<path>` 字符串，确保编辑器与对话内联图像素级一致。

import rough from "roughjs";
import type { Drawable, PathInfo, Options as RoughOptions } from "roughjs/bin/core";
import {
  getSketchStyleConfig,
  hashElementSeed,
  resolveRoughFillStyle,
  type SketchStylePreset,
} from "./theme";
import type { Bounds, BoxShapeKind, CornerStyle, FillMode, Point, StrokeStyle } from "./types";

const generator = rough.generator();

type CachedPaths = {
  paths: PathInfo[];
  path2ds: (Path2D | null)[] | null;
};

/** 有界 LRU 几何缓存：拖动/平移期间复用路径并在缩放/重绘时免去重复随机计算。 */
const PATH_CACHE_LIMIT = 512;
const pathCache = new Map<string, CachedPaths>();

function cachedPaths(key: string, build: () => Drawable[]): CachedPaths {
  const hit = pathCache.get(key);
  if (hit) {
    pathCache.delete(key);
    pathCache.set(key, hit);
    return hit;
  }
  const drawables = build();
  const paths: PathInfo[] = [];
  for (const drawable of drawables) {
    paths.push(...generator.toPaths(drawable));
  }
  const entry: CachedPaths = { paths, path2ds: null };
  pathCache.set(key, entry);
  if (pathCache.size > PATH_CACHE_LIMIT) {
    const oldest = pathCache.keys().next().value;
    if (oldest !== undefined) pathCache.delete(oldest);
  }
  return entry;
}

function getPath2Ds(entry: CachedPaths): (Path2D | null)[] {
  if (entry.path2ds) return entry.path2ds;
  if (typeof Path2D === "undefined") {
    entry.path2ds = entry.paths.map(() => null);
  } else {
    entry.path2ds = entry.paths.map((p) => (p.d ? new Path2D(p.d) : null));
  }
  return entry.path2ds;
}

function escXml(str: string): string {
  return str
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&apos;");
}

function fmt(n: number): string {
  return Number.isInteger(n) ? String(n) : n.toFixed(2);
}

function dashArrayFor(style: StrokeStyle, strokeWidth: number): number[] | undefined {
  if (style === "dashed") {
    return [Math.max(8, strokeWidth * 3.2), Math.max(6, strokeWidth * 2.4)];
  }
  if (style === "dotted") {
    return [Math.max(1.5, strokeWidth * 0.7), Math.max(5.5, strokeWidth * 2.2)];
  }
  return undefined;
}

/** 生成圆角矩形 SVG 路径（支持独立 rx/ry，兼容 pill 胶囊与普通圆角）。 */
export function buildRoundedRectPath(
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
): string {
  const rad = Math.max(0, Math.min(r, w / 2, h / 2));
  if (rad <= 0.1) {
    return `M ${fmt(x)} ${fmt(y)} L ${fmt(x + w)} ${fmt(y)} L ${fmt(x + w)} ${fmt(y + h)} L ${fmt(x)} ${fmt(y + h)} Z`;
  }
  const x2 = x + w;
  const y2 = y + h;
  return [
    `M ${fmt(x + rad)} ${fmt(y)}`,
    `L ${fmt(x2 - rad)} ${fmt(y)}`,
    `Q ${fmt(x2)} ${fmt(y)} ${fmt(x2)} ${fmt(y + rad)}`,
    `L ${fmt(x2)} ${fmt(y2 - rad)}`,
    `Q ${fmt(x2)} ${fmt(y2)} ${fmt(x2 - rad)} ${fmt(y2)}`,
    `L ${fmt(x + rad)} ${fmt(y2)}`,
    `Q ${fmt(x)} ${fmt(y2)} ${fmt(x)} ${fmt(y2 - rad)}`,
    `L ${fmt(x)} ${fmt(y + rad)}`,
    `Q ${fmt(x)} ${fmt(y)} ${fmt(x + rad)} ${fmt(y)}`,
    "Z",
  ].join(" ");
}

/** 生成圆柱体（数据库/存储）的外轮廓路径与顶盖内弧路径。 */
export function buildCylinderPaths(bounds: Bounds): {
  bodyPath: string;
  topCapArcPath: string;
  ry: number;
} {
  const { x, y, width: w, height: h } = bounds;
  const rx = w / 2;
  const ry = Math.max(6, Math.min(18, h * 0.16, w * 0.18));
  const topY = y + ry;
  const bottomY = y + h - ry;
  const x2 = x + w;
  // 完整外轮廓：顶椭圆上半弧 → 右侧竖线 → 底椭圆下半弧 → 左侧竖线闭合
  const bodyPath = [
    `M ${fmt(x)} ${fmt(topY)}`,
    `A ${fmt(rx)} ${fmt(ry)} 0 0 1 ${fmt(x2)} ${fmt(topY)}`,
    `L ${fmt(x2)} ${fmt(bottomY)}`,
    `A ${fmt(rx)} ${fmt(ry)} 0 0 1 ${fmt(x)} ${fmt(bottomY)}`,
    "Z",
  ].join(" ");
  // 顶盖前缘弧线（左端经前下方到右端），营造 3D 圆柱顶盖感
  const topCapArcPath = `M ${fmt(x)} ${fmt(topY)} A ${fmt(rx)} ${fmt(ry)} 0 0 0 ${fmt(x2)} ${fmt(topY)}`;
  return { bodyPath, topCapArcPath, ry };
}

/** 生成菱形（判断节点）闭合路径。 */
export function buildDiamondPath(bounds: Bounds): string {
  const { x, y, width: w, height: h } = bounds;
  const cx = x + w / 2;
  const cy = y + h / 2;
  return `M ${fmt(cx)} ${fmt(y)} L ${fmt(x + w)} ${fmt(cy)} L ${fmt(cx)} ${fmt(y + h)} L ${fmt(x)} ${fmt(cy)} Z`;
}

/** 生成圆角折线 SVG 路径（用于正交 elbow 连线）。 */
export function buildElbowSvgPath(pts: readonly Point[]): string {
  if (pts.length === 0) return "";
  if (pts.length === 1) return `M ${fmt(pts[0].x)} ${fmt(pts[0].y)}`;
  if (pts.length === 2) {
    return `M ${fmt(pts[0].x)} ${fmt(pts[0].y)} L ${fmt(pts[1].x)} ${fmt(pts[1].y)}`;
  }
  const parts: string[] = [`M ${fmt(pts[0].x)} ${fmt(pts[0].y)}`];
  for (let i = 1; i < pts.length - 1; i++) {
    const prev = pts[i - 1];
    const curr = pts[i];
    const next = pts[i + 1];
    const d1 = Math.hypot(curr.x - prev.x, curr.y - prev.y);
    const d2 = Math.hypot(next.x - curr.x, next.y - curr.y);
    const r = Math.min(10, d1 / 2, d2 / 2);
    if (r < 0.5) {
      parts.push(`L ${fmt(curr.x)} ${fmt(curr.y)}`);
      continue;
    }
    const pStart = {
      x: curr.x - ((curr.x - prev.x) / d1) * r,
      y: curr.y - ((curr.y - prev.y) / d1) * r,
    };
    const pEnd = {
      x: curr.x + ((next.x - curr.x) / d2) * r,
      y: curr.y + ((next.y - curr.y) / d2) * r,
    };
    parts.push(
      `L ${fmt(pStart.x)} ${fmt(pStart.y)} Q ${fmt(curr.x)} ${fmt(curr.y)} ${fmt(pEnd.x)} ${fmt(pEnd.y)}`,
    );
  }
  const last = pts[pts.length - 1];
  parts.push(`L ${fmt(last.x)} ${fmt(last.y)}`);
  return parts.join(" ");
}

/** 生成平滑二次贝塞尔中点曲线 SVG 路径（用于 curved 连线）。 */
export function buildCurvedSvgPath(controlPoints: readonly Point[]): string {
  if (controlPoints.length < 2) return "";
  if (controlPoints.length === 2) {
    return `M ${fmt(controlPoints[0].x)} ${fmt(controlPoints[0].y)} L ${fmt(controlPoints[1].x)} ${fmt(controlPoints[1].y)}`;
  }
  const parts: string[] = [`M ${fmt(controlPoints[0].x)} ${fmt(controlPoints[0].y)}`];
  for (let i = 1; i < controlPoints.length - 1; i++) {
    const midX = (controlPoints[i].x + controlPoints[i + 1].x) / 2;
    const midY = (controlPoints[i].y + controlPoints[i + 1].y) / 2;
    parts.push(`Q ${fmt(controlPoints[i].x)} ${fmt(controlPoints[i].y)} ${fmt(midX)} ${fmt(midY)}`);
  }
  const last = controlPoints[controlPoints.length - 1];
  parts.push(`L ${fmt(last.x)} ${fmt(last.y)}`);
  return parts.join(" ");
}

export type RoughBoxParams = {
  id: string;
  seed?: number;
  shape: BoxShapeKind;
  bounds: Bounds;
  strokeColor: string;
  fillColor: string;
  fillMode: FillMode;
  strokeWidth: number;
  strokeStyle: StrokeStyle;
  cornerStyle?: CornerStyle;
  preset: SketchStylePreset;
};

/** 为任意容器图形生成确定性 roughjs 矢量路径集合（支持 5 种形状 + 3 种预设）。 */
export function buildRoughBoxPaths(params: RoughBoxParams): CachedPaths {
  const cfg = getSketchStyleConfig(params.preset);
  const seed = params.seed ?? hashElementSeed(params.id);
  const sw = Math.max(1, params.strokeWidth * cfg.strokeWidthScale);
  const strokeDash = dashArrayFor(params.strokeStyle, sw);
  const hasFill = params.fillMode !== "none" && params.fillColor !== "transparent";
  const roughFillStyle = resolveRoughFillStyle(params.fillMode, cfg);

  const key = [
    "box",
    params.preset,
    seed,
    params.shape,
    fmt(params.bounds.x),
    fmt(params.bounds.y),
    fmt(params.bounds.width),
    fmt(params.bounds.height),
    params.strokeColor,
    hasFill ? params.fillColor : "none",
    params.fillMode,
    fmt(sw),
    params.strokeStyle,
    params.cornerStyle ?? "round",
  ].join("|");

  return cachedPaths(key, () => {
    const baseOpts: RoughOptions = {
      seed,
      roughness: cfg.roughness,
      bowing: cfg.bowing,
      stroke: params.strokeColor,
      strokeWidth: sw,
      strokeLineDash: strokeDash,
      disableMultiStroke: cfg.disableMultiStroke || Boolean(strokeDash),
      disableMultiStrokeFill: true,
      fill: hasFill ? params.fillColor : undefined,
      fillStyle: roughFillStyle,
      hachureAngle: cfg.hachureAngle,
      hachureGap: cfg.hachureGap,
      fillWeight: cfg.fillWeight,
      preserveVertices: params.preset === "blueprint",
    };

    const { x, y, width: w, height: h } = params.bounds;
    switch (params.shape) {
      case "ellipse":
        return [generator.ellipse(x + w / 2, y + h / 2, w, h, baseOpts)];
      case "diamond":
        return [
          generator.polygon(
            [
              [x + w / 2, y],
              [x + w, y + h / 2],
              [x + w / 2, y + h],
              [x, y + h / 2],
            ],
            baseOpts,
          ),
        ];
      case "pill": {
        const d = buildRoundedRectPath(x, y, w, h, Math.min(w, h) / 2);
        return [generator.path(d, baseOpts)];
      }
      case "cylinder": {
        const { bodyPath, topCapArcPath } = buildCylinderPaths(params.bounds);
        const body = generator.path(bodyPath, baseOpts);
        const cap = generator.path(topCapArcPath, {
          ...baseOpts,
          seed: seed + 17,
          fill: undefined,
        });
        return [body, cap];
      }
      case "rect": {
        if (params.cornerStyle === "sharp") {
          return [generator.rectangle(x, y, w, h, baseOpts)];
        }
        const r = Math.min(cfg.cornerRadius, w * 0.16, h * 0.16);
        const d = buildRoundedRectPath(x, y, w, h, r);
        return [generator.path(d, baseOpts)];
      }
    }
  });
}

export type RoughPathParams = {
  id: string;
  seed?: number;
  d: string;
  strokeColor: string;
  strokeWidth: number;
  strokeStyle: StrokeStyle;
  preset: SketchStylePreset;
};

/** 为连线/箭头生成确定性 roughjs 矢量路径（支持手绘微抖动与虚线）。 */
export function buildRoughStrokePath(params: RoughPathParams): CachedPaths {
  const cfg = getSketchStyleConfig(params.preset);
  const seed = params.seed ?? hashElementSeed(params.id);
  const sw = Math.max(1, params.strokeWidth * cfg.strokeWidthScale);
  const strokeDash = dashArrayFor(params.strokeStyle, sw);

  const key = [
    "line",
    params.preset,
    seed,
    params.d,
    params.strokeColor,
    fmt(sw),
    params.strokeStyle,
  ].join("|");

  return cachedPaths(key, () => [
    generator.path(params.d, {
      seed,
      // 连线粗糙度比框体略收敛，保证箭头与正交转角清晰不凌乱
      roughness: cfg.roughness * 0.72,
      bowing: cfg.bowing * 0.65,
      stroke: params.strokeColor,
      strokeWidth: sw,
      strokeLineDash: strokeDash,
      disableMultiStroke: true,
      preserveVertices: true,
    }),
  ]);
}

/** 将缓存好的 roughjs PathInfo 列表渲染到 Canvas 2D。 */
export function renderRoughPathsToCanvas(
  ctx: CanvasRenderingContext2D,
  entry: CachedPaths,
  strokeStyle: StrokeStyle,
  strokeWidth: number,
): void {
  const path2ds = getPath2Ds(entry);
  const dash = dashArrayFor(strokeStyle, strokeWidth) ?? [];

  for (let i = 0; i < entry.paths.length; i++) {
    const info = entry.paths[i];
    const p2d = path2ds[i];
    if (!p2d) continue;
    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    if (info.fill && info.fill !== "none") {
      ctx.fillStyle = info.fill;
      ctx.fill(p2d);
    }
    if (info.stroke && info.stroke !== "none") {
      ctx.strokeStyle = info.stroke;
      ctx.lineWidth = info.strokeWidth;
      ctx.setLineDash(dash);
      ctx.stroke(p2d);
    }
    ctx.restore();
  }
}

/** 将缓存好的 roughjs PathInfo 列表序列化为纯矢量 SVG `<path>` 片段。 */
export function roughPathsToSvg(
  entry: CachedPaths,
  strokeStyle: StrokeStyle,
  strokeWidth: number,
): string {
  const dash = dashArrayFor(strokeStyle, strokeWidth);
  const dashAttr = dash && dash.length > 0 ? ` stroke-dasharray="${dash.map(fmt).join(" ")}"` : "";

  return entry.paths
    .map((info) => {
      const fill = info.fill && info.fill !== "none" ? escXml(info.fill) : "none";
      const stroke = info.stroke && info.stroke !== "none" ? escXml(info.stroke) : "none";
      const swAttr = stroke !== "none" ? ` stroke-width="${fmt(info.strokeWidth)}"` : "";
      const strokeDashAttr = stroke !== "none" ? dashAttr : "";
      return `<path d="${escXml(info.d)}" fill="${fill}" stroke="${stroke}"${swAttr}${strokeDashAttr} stroke-linecap="round" stroke-linejoin="round" />`;
    })
    .join("");
}
