// 画板多格式导出（PNG / SVG）、.excalidraw 与 .moc-sketch.json 双向转换及本地自动草稿恢复。

import { nanoid } from "nanoid";
import {
  colorLuminance,
  colorWithAlpha,
  getBoundsCenter,
  getElementLocalBounds,
  getElementWorldBounds,
  getLineLabelCenter,
  getLineRenderPoints,
  getStrokeDash,
  getStrokeGeometry,
  layoutTextLines,
  loadHtmlImage,
  measureTextBounds,
  renderDocument,
  resolveBoxVisualColors,
  resolveCalloutVisualColor,
  resolveCanvasBgHex,
  resolveFontFamily,
  resolveFrameVisualColors,
  resolveLineVisualColor,
  resolveTextPillPalette,
  resolveTextVisualColor,
  unionBounds,
} from "./geometry";
import {
  buildCurvedSvgPath,
  buildCylinderPaths,
  buildDiamondPath,
  buildElbowSvgPath,
  buildRoughBoxPaths,
  buildRoughStrokePath,
  buildRoundedRectPath,
  roughPathsToSvg,
} from "./rough-engine";
import { getSketchStyleConfig, resolveCanvasDark, type SketchStylePreset } from "./theme";
import {
  type Arrowhead,
  type ArrowType,
  type Bounds,
  type BoxShapeElement,
  type ExportArea,
  type FillMode,
  type FontFamily,
  type FrameElement,
  type FreehandElement,
  getLineArrowheads,
  getLinePoints,
  type ImageElement,
  isInfiniteCanvas,
  type LineElement,
  type Point,
  type SketchDocument,
  type SketchElement,
  type SpotlightElement,
  type StrokePoint,
  type StrokeStyle,
  type TextAlign,
  type TextElement,
  withLinePoints,
} from "./types";

export type ExportOptions = {
  scale?: 1 | 2;
  includeBackground?: boolean;
  area?: ExportArea;
  selectedIds?: readonly string[];
  padding?: number;
  stylePreset?: SketchStylePreset;
  hostDark?: boolean;
};

/** 按导出模式计算逻辑画布裁剪包围盒（支持无限画布紧包、固定画幅、底图外扩批注与仅选区）。 */
export function computeExportBounds(doc: SketchDocument, options?: ExportOptions): Bounds {
  const area = options?.area ?? "auto";
  const pad = options?.padding ?? 32;

  if (area === "selection" && options?.selectedIds && options.selectedIds.length > 0) {
    const active = new Set(options.selectedIds);
    const picked = doc.elements.filter((el) => active.has(el.id));
    const u = unionBounds(picked.map(getElementWorldBounds));
    if (u) {
      return {
        x: Math.floor(u.x - pad),
        y: Math.floor(u.y - pad),
        width: Math.max(16, Math.ceil(u.width + pad * 2)),
        height: Math.max(16, Math.ceil(u.height + pad * 2)),
      };
    }
  }

  if (area === "paper" || area === "background-only") {
    return { x: 0, y: 0, width: doc.width, height: doc.height };
  }

  // auto 模式：
  // - 无限画布：按所有元素包围盒 + 留白自动裁切
  // - 有底图：默认包住底图 + 所有超出底图外侧的批注元素
  // - 固定画幅无底图：严格按画幅宽高导出
  if (isInfiniteCanvas(doc)) {
    const u = unionBounds(doc.elements.map(getElementWorldBounds));
    if (u) {
      return {
        x: Math.floor(u.x - pad),
        y: Math.floor(u.y - pad),
        width: Math.max(64, Math.ceil(u.width + pad * 2)),
        height: Math.max(64, Math.ceil(u.height + pad * 2)),
      };
    }
    return { x: 0, y: 0, width: 800, height: 600 };
  }

  if (doc.backgroundImage) {
    const bgBounds: Bounds = { x: 0, y: 0, width: doc.width, height: doc.height };
    const elUnion = unionBounds(doc.elements.map(getElementWorldBounds));
    if (!elUnion) return bgBounds;
    // 若元素全部落在底图内部，保持原始底图尺寸无多余留白；若超出底图则平滑外扩包住批注
    const outside =
      elUnion.x < -1 ||
      elUnion.y < -1 ||
      elUnion.x + elUnion.width > doc.width + 1 ||
      elUnion.y + elUnion.height > doc.height + 1;
    if (!outside) return bgBounds;
    const expanded: Bounds = {
      x: elUnion.x - 16,
      y: elUnion.y - 16,
      width: elUnion.width + 32,
      height: elUnion.height + 32,
    };
    const merged = unionBounds([bgBounds, expanded]) ?? bgBounds;
    return {
      x: Math.floor(merged.x),
      y: Math.floor(merged.y),
      width: Math.ceil(merged.width),
      height: Math.ceil(merged.height),
    };
  }

  return { x: 0, y: 0, width: doc.width, height: doc.height };
}

/** 将文档渲染到离屏 Canvas 并导出 PNG Blob / Data URL / Base64。 */
export async function exportDocumentToPng(
  doc: SketchDocument,
  cache?: Map<string, HTMLImageElement>,
  options?: ExportOptions,
): Promise<{ blob: Blob; dataUrl: string; base64: string; width: number; height: number }> {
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

  const bounds = computeExportBounds(doc, options);
  const scale = options?.scale ?? 1;
  // 限制最大导出边防止极端大画布导致浏览器 canvas 内存溢出
  const maxPx = 4096;
  const effScale = Math.min(scale, maxPx / Math.max(1, bounds.width, bounds.height));
  const outW = Math.max(1, Math.round(bounds.width * effScale));
  const outH = Math.max(1, Math.round(bounds.height * effScale));

  const canvas = document.createElement("canvas");
  canvas.width = outW;
  canvas.height = outH;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas 2D context unavailable");

  ctx.scale(effScale, effScale);
  ctx.translate(-bounds.x, -bounds.y);
  const onlyIds =
    options?.area === "selection" && options.selectedIds && options.selectedIds.length > 0
      ? new Set(options.selectedIds)
      : undefined;

  renderDocument(ctx, doc, (src) => imageMap.get(src) ?? null, {
    forExport: true,
    includeBackground: options?.includeBackground ?? true,
    renderBounds: bounds,
    onlyIds,
    stylePreset: options?.stylePreset,
    hostDark: options?.hostDark,
  });

  const dataUrl = canvas.toDataURL("image/png");
  const base64 = dataUrl.slice("data:image/png;base64,".length);
  const blob = await new Promise<Blob>((resolve, reject) => {
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error("Failed to encode PNG"))), "image/png");
  });
  return { blob, dataUrl, base64, width: outW, height: outH };
}

// ============================================================================
// 纯矢量 SVG 导出
// ============================================================================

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

function buildArrowheadSvg(
  tip: Point,
  angle: number,
  head: Arrowhead,
  strokeWidth: number,
  color: string,
  bgHex: string,
): string {
  if (head === "none") return "";
  const size = Math.max(12, strokeWidth * 3.5);
  const sw = Math.max(1.8, strokeWidth);
  const spread = Math.PI / 6.2;
  const pA = {
    x: tip.x - size * Math.cos(angle - spread),
    y: tip.y - size * Math.sin(angle - spread),
  };
  const pB = {
    x: tip.x - size * Math.cos(angle + spread),
    y: tip.y - size * Math.sin(angle + spread),
  };

  switch (head) {
    case "arrow":
      return `<path d="M ${fmt(pA.x)} ${fmt(pA.y)} L ${fmt(tip.x)} ${fmt(tip.y)} L ${fmt(pB.x)} ${fmt(pB.y)}" fill="none" stroke="${escXml(color)}" stroke-width="${fmt(sw)}" stroke-linecap="round" stroke-linejoin="round" />`;
    case "triangle":
    case "triangle-outline":
      return `<polygon points="${fmt(tip.x)},${fmt(tip.y)} ${fmt(pA.x)},${fmt(pA.y)} ${fmt(pB.x)},${fmt(pB.y)}" fill="${escXml(head === "triangle-outline" ? bgHex : color)}" stroke="${escXml(color)}" stroke-width="${fmt(head === "triangle-outline" ? sw : 0)}" stroke-linejoin="round" />`;
    case "circle":
    case "circle-outline": {
      const r = Math.max(4.5, strokeWidth * 1.45);
      const cx = tip.x - Math.cos(angle) * r;
      const cy = tip.y - Math.sin(angle) * r;
      return `<circle cx="${fmt(cx)}" cy="${fmt(cy)}" r="${fmt(r)}" fill="${escXml(head === "circle-outline" ? bgHex : color)}" stroke="${escXml(color)}" stroke-width="${fmt(head === "circle-outline" ? sw : 0)}" />`;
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
      return `<polygon points="${fmt(tip.x)},${fmt(tip.y)} ${fmt(mid.x + perpX)},${fmt(mid.y + perpY)} ${fmt(back.x)},${fmt(back.y)} ${fmt(mid.x - perpX)},${fmt(mid.y - perpY)}" fill="${escXml(color)}" />`;
    }
    case "bar": {
      const half = size * 0.45;
      const perpX = -Math.sin(angle) * half;
      const perpY = Math.cos(angle) * half;
      return `<line x1="${fmt(tip.x - perpX)}" y1="${fmt(tip.y - perpY)}" x2="${fmt(tip.x + perpX)}" y2="${fmt(tip.y + perpY)}" stroke="${escXml(color)}" stroke-width="${fmt(sw)}" stroke-linecap="round" />`;
    }
  }
}

/** 将文档导出为标准独立 SVG 字符串（含风格预设、roughjs 手绘笔触、语义深浅色、分组框与聚光灯反向遮罩）。 */
export function exportDocumentToSvg(doc: SketchDocument, options?: ExportOptions): string {
  const bounds = computeExportBounds(doc, options);
  const includeBackground = options?.includeBackground ?? true;
  const hostDark = Boolean(options?.hostDark);
  const preset: SketchStylePreset = options?.stylePreset ?? doc.style ?? "hand-drawn";
  const styleCfg = getSketchStyleConfig(preset);
  const isDark = resolveCanvasDark(doc.background, doc.backgroundColor, hostDark);
  const bgHex = resolveCanvasBgHex(doc, hostDark);
  const onlyIds =
    options?.area === "selection" && options.selectedIds && options.selectedIds.length > 0
      ? new Set(options.selectedIds)
      : undefined;

  const defs: string[] = [];
  const body: string[] = [];
  let defSeq = 0;

  const ensureHatchPattern = (mode: FillMode, fillColor: string, strokeWidth: number): string => {
    const id = `hatch-${++defSeq}`;
    const step = Math.max(9, strokeWidth * 2.4);
    const lw = Math.max(1.25, Math.min(2.6, strokeWidth * 0.42));
    const col = colorWithAlpha(fillColor, 0.55);
    const lines =
      mode === "cross-hatch"
        ? `<line x1="0" y1="${fmt(step)}" x2="${fmt(step)}" y2="0" stroke="${escXml(col)}" stroke-width="${fmt(lw)}" /><line x1="0" y1="0" x2="${fmt(step)}" y2="${fmt(step)}" stroke="${escXml(col)}" stroke-width="${fmt(lw)}" />`
        : `<line x1="0" y1="${fmt(step)}" x2="${fmt(step)}" y2="0" stroke="${escXml(col)}" stroke-width="${fmt(lw)}" />`;
    defs.push(
      `<pattern id="${id}" width="${fmt(step)}" height="${fmt(step)}" patternUnits="userSpaceOnUse">${lines}</pattern>`,
    );
    return `url(#${id})`;
  };

  if (includeBackground) {
    if (doc.background !== "transparent") {
      body.push(
        `<rect x="${fmt(bounds.x)}" y="${fmt(bounds.y)}" width="${fmt(bounds.width)}" height="${fmt(bounds.height)}" fill="${escXml(bgHex)}" />`,
      );
    }
    if (doc.backgroundImage) {
      const bg = doc.backgroundImage;
      const swapped = bg.rotate === 90 || bg.rotate === 270;
      const drawW = swapped ? doc.height : doc.width;
      const drawH = swapped ? doc.width : doc.height;
      const transform = bg.rotate
        ? ` transform="translate(${fmt(doc.width / 2)} ${fmt(doc.height / 2)}) rotate(${bg.rotate}) translate(${fmt(-drawW / 2)} ${fmt(-drawH / 2)})"`
        : "";
      body.push(
        `<image href="${escXml(bg.src)}" x="0" y="0" width="${fmt(drawW)}" height="${fmt(drawH)}" preserveAspectRatio="none"${transform} />`,
      );
    }
  }

  const visible = doc.elements.filter((el) => (!onlyIds ? true : onlyIds.has(el.id)));
  const spotlights = visible.filter((el): el is SpotlightElement => el.kind === "spotlight");
  let spotlightDone = false;

  for (const el of visible) {
    if (el.kind === "spotlight") {
      if (!spotlightDone && spotlights.length > 0) {
        spotlightDone = true;
        const maskId = `spotlight-mask-${++defSeq}`;
        const maxDim = Math.max(...spotlights.map((s) => s.dimOpacity));
        const holes = spotlights
          .map((s) => {
            const loc = getElementLocalBounds(s);
            const c = getBoundsCenter(loc);
            const rot = s.rotation
              ? ` transform="rotate(${fmt((s.rotation * 180) / Math.PI)} ${fmt(c.x)} ${fmt(c.y)})"`
              : "";
            if (s.shape === "ellipse") {
              return `<ellipse cx="${fmt(c.x)}" cy="${fmt(c.y)}" rx="${fmt(loc.width / 2)}" ry="${fmt(loc.height / 2)}" fill="black"${rot} />`;
            }
            const r =
              s.cornerStyle === "sharp" ? 0 : Math.min(12, loc.width * 0.12, loc.height * 0.12);
            return `<rect x="${fmt(loc.x)}" y="${fmt(loc.y)}" width="${fmt(loc.width)}" height="${fmt(loc.height)}" rx="${fmt(r)}" fill="black"${rot} />`;
          })
          .join("");
        defs.push(
          `<mask id="${maskId}"><rect x="${fmt(bounds.x)}" y="${fmt(bounds.y)}" width="${fmt(bounds.width)}" height="${fmt(bounds.height)}" fill="white" />${holes}</mask>`,
        );
        body.push(
          `<rect x="${fmt(bounds.x)}" y="${fmt(bounds.y)}" width="${fmt(bounds.width)}" height="${fmt(bounds.height)}" fill="rgba(9,9,11,${fmt(maxDim)})" mask="url(#${maskId})" />`,
        );
      }
      continue;
    }

    const local = getElementLocalBounds(el);
    const center = getBoundsCenter(local);
    const rotAttr = el.rotation
      ? ` transform="rotate(${fmt((el.rotation * 180) / Math.PI)} ${fmt(center.x)} ${fmt(center.y)})"`
      : "";
    const opAttr = el.opacity < 0.999 ? ` opacity="${fmt(el.opacity)}"` : "";

    switch (el.kind) {
      case "stroke": {
        const { d } = getStrokeGeometry(el);
        const parts: string[] = [];
        if (
          el.fillColor &&
          el.fillColor !== "transparent" &&
          el.fillMode &&
          el.fillMode !== "none" &&
          el.points.length >= 3
        ) {
          const ptsStr = el.points.map(([x, y]) => `${fmt(x)},${fmt(y)}`).join(" ");
          const fillAttr =
            el.fillMode === "hachure" || el.fillMode === "cross-hatch"
              ? ensureHatchPattern(el.fillMode, el.fillColor, el.size)
              : el.fillMode === "translucent"
                ? colorWithAlpha(el.fillColor, 0.22)
                : el.fillColor;
          parts.push(`<polygon points="${ptsStr}" fill="${escXml(fillAttr)}" />`);
        }
        if (d) parts.push(`<path d="${d}" fill="${escXml(el.color)}" />`);
        body.push(`<g${rotAttr}${opAttr}>${parts.join("")}</g>`);
        break;
      }
      case "frame": {
        const fc = resolveFrameVisualColors(el, isDark);
        const r =
          el.cornerStyle === "sharp" ? 0 : Math.min(14, local.width * 0.1, local.height * 0.1);
        const bgTag = `<rect x="${fmt(local.x)}" y="${fmt(local.y)}" width="${fmt(local.width)}" height="${fmt(local.height)}" rx="${fmt(r)}" fill="${escXml(fc.fill)}" />`;
        let borderTag: string;
        if (preset !== "clean") {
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
          borderTag = roughPathsToSvg(roughFrame, el.strokeStyle, el.strokeWidth);
        } else {
          const dash = getStrokeDash(el.strokeStyle, el.strokeWidth);
          const dashAttr = dash.length > 0 ? ` stroke-dasharray="${dash.map(fmt).join(" ")}"` : "";
          borderTag = `<rect x="${fmt(local.x)}" y="${fmt(local.y)}" width="${fmt(local.width)}" height="${fmt(local.height)}" rx="${fmt(r)}" fill="none" stroke="${escXml(fc.stroke)}" stroke-width="${fmt(el.strokeWidth)}"${dashAttr} />`;
        }
        let titleTag = "";
        if (el.title?.trim()) {
          const fs = 13;
          const fam = resolveFontFamily(styleCfg.defaultFont);
          titleTag = `<text x="${fmt(local.x + 14)}" y="${fmt(local.y + 10 + fs * 0.88)}" fill="${escXml(fc.title)}" font-size="${fmt(fs)}" font-weight="600" font-family="${escXml(fam)}">${escXml(el.title.trim())}</text>`;
        }
        body.push(`<g${rotAttr}${opAttr}>${bgTag}${borderTag}${titleTag}</g>`);
        break;
      }
      case "box": {
        const vc = resolveBoxVisualColors(el, isDark, preset);
        let shapeTag: string;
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
          shapeTag = roughPathsToSvg(roughBox, el.strokeStyle, el.strokeWidth);
        } else {
          const sw = Math.max(1, el.strokeWidth * styleCfg.strokeWidthScale);
          let fillAttr = "none";
          if (el.fillMode === "hachure" || el.fillMode === "cross-hatch") {
            fillAttr = ensureHatchPattern(el.fillMode, vc.fill, el.strokeWidth);
          } else if (el.fillMode !== "none" && vc.fill !== "transparent") {
            fillAttr = vc.fill;
          }
          const dash = getStrokeDash(el.strokeStyle, el.strokeWidth);
          const dashAttr = dash.length > 0 ? ` stroke-dasharray="${dash.map(fmt).join(" ")}"` : "";
          if (el.shape === "ellipse") {
            shapeTag = `<ellipse cx="${fmt(local.x + local.width / 2)}" cy="${fmt(local.y + local.height / 2)}" rx="${fmt(local.width / 2)}" ry="${fmt(local.height / 2)}" fill="${escXml(fillAttr)}" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}"${dashAttr} />`;
          } else if (el.shape === "diamond") {
            shapeTag = `<path d="${buildDiamondPath(local)}" fill="${escXml(fillAttr)}" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}" stroke-linejoin="round"${dashAttr} />`;
          } else if (el.shape === "pill") {
            shapeTag = `<path d="${buildRoundedRectPath(local.x, local.y, local.width, local.height, Math.min(local.width, local.height) / 2)}" fill="${escXml(fillAttr)}" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}"${dashAttr} />`;
          } else if (el.shape === "cylinder") {
            const { bodyPath, topCapArcPath } = buildCylinderPaths(local);
            shapeTag = `<path d="${bodyPath}" fill="${escXml(fillAttr)}" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}" stroke-linejoin="round"${dashAttr} /><path d="${topCapArcPath}" fill="none" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}"${dashAttr} />`;
          } else {
            shapeTag = `<rect x="${fmt(local.x)}" y="${fmt(local.y)}" width="${fmt(local.width)}" height="${fmt(local.height)}" rx="${fmt(el.cornerStyle === "sharp" ? 0 : Math.min(styleCfg.cornerRadius, local.width * 0.14, local.height * 0.14))}" fill="${escXml(fillAttr)}" stroke="${escXml(vc.stroke)}" stroke-width="${fmt(sw)}" stroke-linejoin="${el.cornerStyle === "sharp" ? "miter" : "round"}"${dashAttr} />`;
          }
        }

        let textTag = "";
        const mainText = el.boundText?.text.trim() ?? "";
        const subText = el.sublabel?.trim() ?? "";
        if (mainText || subText) {
          const bt = el.boundText;
          const fs = bt?.fontSize ?? 16;
          const family = bt?.fontFamily ?? styleCfg.defaultFont;
          const fam = resolveFontFamily(family);
          const align = bt?.align ?? "center";
          const padX = Math.max(10, el.strokeWidth + 8);
          const usableW =
            el.shape === "diamond"
              ? local.width * 0.62
              : el.shape === "ellipse"
                ? local.width * 0.74
                : local.width;
          const maxW = Math.max(fs, usableW - padX * 2);
          const mainLaid = mainText ? layoutTextLines(mainText, fs, family, maxW) : null;
          const subFs = Math.max(11, Math.round(fs * 0.78));
          const subLaid = subText ? layoutTextLines(subText, subFs, family, maxW, 400) : null;
          const mainH = mainLaid ? mainLaid.lines.length * mainLaid.lineHeight : 0;
          const subGap = mainLaid && subLaid ? 4 : 0;
          const subH = subLaid ? subLaid.lines.length * subLaid.lineHeight : 0;
          const totalH = mainH + subGap + subH;
          const cylOffset =
            el.shape === "cylinder"
              ? Math.min(18, local.height * 0.16, local.width * 0.18) * 0.45
              : 0;
          const startY = local.y + cylOffset + (local.height - cylOffset - totalH) / 2;
          const textX =
            align === "left"
              ? local.x + padX
              : align === "right"
                ? local.x + local.width - padX
                : local.x + local.width / 2;
          const anchor = align === "left" ? "start" : align === "right" ? "end" : "middle";
          const parts: string[] = [];
          if (mainLaid) {
            const tspans = mainLaid.lines
              .map(
                (line, i) =>
                  `<tspan x="${fmt(textX)}" y="${fmt(startY + i * mainLaid.lineHeight + fs)}">${escXml(line)}</tspan>`,
              )
              .join("");
            parts.push(
              `<text fill="${escXml(vc.text)}" font-size="${fmt(fs)}" font-weight="500" font-family="${escXml(fam)}" text-anchor="${anchor}">${tspans}</text>`,
            );
          }
          if (subLaid) {
            const subStartY = startY + mainH + subGap;
            const tspans = subLaid.lines
              .map(
                (line, i) =>
                  `<tspan x="${fmt(textX)}" y="${fmt(subStartY + i * subLaid.lineHeight + subFs)}">${escXml(line)}</tspan>`,
              )
              .join("");
            parts.push(
              `<text fill="${escXml(vc.subtext)}" font-size="${fmt(subFs)}" font-weight="400" font-family="${escXml(fam)}" text-anchor="${anchor}">${tspans}</text>`,
            );
          }
          textTag = parts.join("");
        }
        body.push(`<g${rotAttr}${opAttr}>${shapeTag}${textTag}</g>`);
        break;
      }
      case "line": {
        const { controlPoints, pathPoints } = getLineRenderPoints(el, doc.elements);
        if (pathPoints.length < 2) break;
        const arrowType = el.arrowType ?? "sharp";
        const heads = getLineArrowheads(el);
        const lineColor = resolveLineVisualColor(el, isDark);

        let d: string;
        if (arrowType === "curved" && controlPoints.length >= 3) {
          d = buildCurvedSvgPath(controlPoints);
        } else if (arrowType === "elbow" && pathPoints.length >= 3) {
          d = buildElbowSvgPath(pathPoints);
        } else {
          d = pathPoints
            .map((pt, idx) => `${idx === 0 ? "M" : "L"} ${fmt(pt.x)} ${fmt(pt.y)}`)
            .join(" ");
        }

        let strokeSvg: string;
        if (preset !== "clean") {
          const roughLine = buildRoughStrokePath({
            id: el.id,
            seed: el.seed,
            d,
            strokeColor: lineColor,
            strokeWidth: el.strokeWidth,
            strokeStyle: el.strokeStyle,
            preset,
          });
          strokeSvg = roughPathsToSvg(roughLine, el.strokeStyle, el.strokeWidth);
        } else {
          const sw = Math.max(1, el.strokeWidth * styleCfg.strokeWidthScale);
          const dash = getStrokeDash(el.strokeStyle, el.strokeWidth);
          const dashAttr = dash.length > 0 ? ` stroke-dasharray="${dash.map(fmt).join(" ")}"` : "";
          strokeSvg = `<path d="${d}" fill="none" stroke="${escXml(lineColor)}" stroke-width="${fmt(sw)}" stroke-linecap="round" stroke-linejoin="round"${dashAttr} />`;
        }

        const p0 = pathPoints[0];
        const p1 = pathPoints[1];
        const pLast = pathPoints[pathPoints.length - 1];
        const pPrev = pathPoints[pathPoints.length - 2];
        const startHead = buildArrowheadSvg(
          p0,
          Math.atan2(p0.y - p1.y, p0.x - p1.x),
          heads.start,
          el.strokeWidth,
          lineColor,
          bgHex,
        );
        const endHead = buildArrowheadSvg(
          pLast,
          Math.atan2(pLast.y - pPrev.y, pLast.x - pPrev.x),
          heads.end,
          el.strokeWidth,
          lineColor,
          bgHex,
        );
        let labelSvg = "";
        if (el.label?.text.trim()) {
          const mid = getLineLabelCenter(el, pathPoints);
          const fs = el.label.fontSize ?? 13;
          const family = el.label.fontFamily ?? styleCfg.defaultFont;
          const fam = resolveFontFamily(family);
          const laid = layoutTextLines(el.label.text, fs, family);
          const bw = laid.maxLineWidth + 16;
          const bh = laid.lines.length * laid.lineHeight + 8;
          const startY = mid.y - (laid.lines.length * laid.lineHeight) / 2;
          const tspans = laid.lines
            .map(
              (line, i) =>
                `<tspan x="${fmt(mid.x)}" y="${fmt(startY + i * laid.lineHeight + fs)}">${escXml(line)}</tspan>`,
            )
            .join("");
          labelSvg = `<rect x="${fmt(mid.x - bw / 2)}" y="${fmt(mid.y - bh / 2)}" width="${fmt(bw)}" height="${fmt(bh)}" rx="6" fill="${escXml(bgHex)}" /><text fill="${escXml(el.label.color ?? lineColor)}" font-size="${fmt(fs)}" font-weight="500" font-family="${escXml(fam)}" text-anchor="middle">${tspans}</text>`;
        }
        body.push(`<g${rotAttr}${opAttr}>${strokeSvg}${startHead}${endHead}${labelSvg}</g>`);
        break;
      }
      case "callout": {
        const cColor = resolveCalloutVisualColor(el, isDark);
        const light = colorLuminance(cColor) > 0.6;
        let ptrSvg = "";
        if (el.pointer) {
          const dx = el.pointer.x - el.x;
          const dy = el.pointer.y - el.y;
          if (Math.hypot(dx, dy) > el.radius + 4) {
            const angle = Math.atan2(dy, dx);
            const sw = Math.max(2.5, el.radius * 0.14);
            ptrSvg = `<line x1="${fmt(el.x + Math.cos(angle) * (el.radius + 1))}" y1="${fmt(el.y + Math.sin(angle) * (el.radius + 1))}" x2="${fmt(el.pointer.x)}" y2="${fmt(el.pointer.y)}" stroke="${escXml(cColor)}" stroke-width="${fmt(sw)}" stroke-linecap="round" />${buildArrowheadSvg(el.pointer, angle, "triangle", sw, cColor, bgHex)}`;
          }
        }
        body.push(
          `<g${rotAttr}${opAttr}>${ptrSvg}<circle cx="${fmt(el.x)}" cy="${fmt(el.y)}" r="${fmt(el.radius)}" fill="${escXml(cColor)}" stroke="${light ? "rgba(0,0,0,0.22)" : "rgba(255,255,255,0.92)"}" stroke-width="${fmt(Math.max(2, el.radius * 0.14))}" /><text x="${fmt(el.x)}" y="${fmt(el.y + el.radius * 0.05)}" fill="${light ? "#111111" : "#ffffff"}" font-size="${fmt(Math.round(el.radius * 1.05))}" font-weight="600" font-family="${escXml(resolveFontFamily("sans"))}" text-anchor="middle" dominant-baseline="central">${el.number}</text></g>`,
        );
        break;
      }
      case "text": {
        const textColor = resolveTextVisualColor(el, isDark);
        const family = el.fontFamily ?? styleCfg.defaultFont;
        const measured = measureTextBounds({ ...el, fontFamily: family });
        const fam = resolveFontFamily(family);
        const align: TextAlign = el.align ?? "left";
        const anchor = align === "center" ? "middle" : align === "right" ? "end" : "start";
        const textX =
          align === "center"
            ? el.x + measured.contentWidth / 2
            : align === "right"
              ? el.x + measured.contentWidth
              : el.x;
        let pillSvg = "";
        if (el.pill) {
          const p = resolveTextPillPalette(textColor, doc.background, doc.backgroundColor);
          pillSvg = `<rect x="${fmt(measured.bounds.x)}" y="${fmt(measured.bounds.y)}" width="${fmt(measured.bounds.width)}" height="${fmt(measured.bounds.height)}" rx="${fmt(Math.min(10, el.fontSize * 0.34))}" fill="${escXml(p.bg)}" stroke="${escXml(p.border)}" stroke-width="1.5" />`;
        }
        const tspans = measured.lines
          .map(
            (line, i) =>
              `<tspan x="${fmt(textX)}" y="${fmt(el.y + i * measured.lineHeight + el.fontSize)}">${escXml(line)}</tspan>`,
          )
          .join("");
        body.push(
          `<g${rotAttr}${opAttr}>${pillSvg}<text fill="${escXml(textColor)}" font-size="${fmt(el.fontSize)}" font-weight="500" font-family="${escXml(fam)}" text-anchor="${anchor}">${tspans}</text></g>`,
        );
        break;
      }
      case "image": {
        body.push(
          `<image href="${escXml(el.src)}" x="${fmt(el.x)}" y="${fmt(el.y)}" width="${fmt(el.width)}" height="${fmt(el.height)}" preserveAspectRatio="none"${rotAttr}${opAttr} />`,
        );
        break;
      }
      case "redact": {
        // SVG 中使用中性实心磨砂块遮蔽敏感区，确保隐私永不泄露
        body.push(
          `<rect x="${fmt(local.x)}" y="${fmt(local.y)}" width="${fmt(local.width)}" height="${fmt(local.height)}" rx="4" fill="#27272a"${rotAttr}${opAttr} />`,
        );
        break;
      }
    }
  }

  return [
    `<svg xmlns="http://www.w3.org/2000/svg" width="${fmt(bounds.width)}" height="${fmt(bounds.height)}" viewBox="${fmt(bounds.x)} ${fmt(bounds.y)} ${fmt(bounds.width)} ${fmt(bounds.height)}">`,
    defs.length > 0 ? `<defs>${defs.join("")}</defs>` : "",
    ...body,
    "</svg>",
  ]
    .filter(Boolean)
    .join("\n");
}

// ============================================================================
// .excalidraw (v2) 与 .moc-sketch.json 双向兼容导入导出
// ============================================================================

type ExcalidrawRawElement = Record<string, unknown>;

type ExcalidrawFilePayload = {
  type: "excalidraw";
  version: 2;
  source: string;
  elements: ExcalidrawRawElement[];
  appState: {
    viewBackgroundColor: string;
    gridSize: number | null;
  };
  files: Record<string, { id: string; mimeType: string; dataURL: string; created: number }>;
};

function mapFontFamilyToExcalidraw(family?: FontFamily): number {
  if (family === "hand") return 1;
  if (family === "mono") return 3;
  return 2;
}

function mapFontFamilyFromExcalidraw(val: unknown): FontFamily {
  if (val === 1 || val === 5) return "hand";
  if (val === 3 || val === 8) return "mono";
  return "sans";
}

function mapFillToExcalidraw(mode: FillMode): string {
  if (mode === "hachure") return "hachure";
  if (mode === "cross-hatch") return "cross-hatch";
  return "solid";
}

function mapArrowheadToExcalidraw(head: Arrowhead): string | null {
  if (head === "none") return null;
  if (head === "triangle-outline") return "triangle_outline";
  if (head === "circle-outline") return "circle_outline";
  if (head === "circle") return "dot";
  return head;
}

function mapArrowheadFromExcalidraw(head: unknown): Arrowhead {
  switch (head) {
    case "arrow":
      return "arrow";
    case "triangle":
      return "triangle";
    case "triangle_outline":
      return "triangle-outline";
    case "dot":
    case "circle":
      return "circle";
    case "circle_outline":
      return "circle-outline";
    case "diamond":
    case "diamond_outline":
      return "diamond";
    case "bar":
      return "bar";
    default:
      return "none";
  }
}

/** 导出为标准 `.excalidraw` v2 JSON（可直接拖入 excalidraw.com 无损编辑）。 */
export function exportToExcalidrawJson(
  doc: SketchDocument,
  options?: { stylePreset?: SketchStylePreset; hostDark?: boolean },
): string {
  const outElements: ExcalidrawRawElement[] = [];
  const files: ExcalidrawFilePayload["files"] = {};
  const now = Date.now();
  const hostDark = Boolean(options?.hostDark);
  const preset: SketchStylePreset = options?.stylePreset ?? doc.style ?? "hand-drawn";
  const isDark = resolveCanvasDark(doc.background, doc.backgroundColor, hostDark);
  const roughness = preset === "hand-drawn" ? 1 : 0;

  const makeBase = (el: SketchElement, bounds: Bounds) => ({
    id: el.id,
    x: bounds.x,
    y: bounds.y,
    width: bounds.width,
    height: bounds.height,
    angle: el.rotation,
    opacity: Math.round(el.opacity * 100),
    groupIds: el.groupIds ?? [],
    locked: Boolean(el.locked),
    roughness,
    seed: el.seed ?? Math.floor(Math.random() * 1_000_000_000),
    version: 1,
    versionNonce: Math.floor(Math.random() * 1_000_000_000),
    isDeleted: false,
    updated: now,
    link: null,
    boundElements: [] as { id: string; type: string }[],
  });

  // 预先统计绑定到容器的箭头 ID，写入容器的 boundElements
  const boundMap = new Map<string, { id: string; type: string }[]>();
  const addBound = (targetId: string, item: { id: string; type: string }) => {
    const list = boundMap.get(targetId);
    if (list) list.push(item);
    else boundMap.set(targetId, [item]);
  };
  for (const el of doc.elements) {
    if (el.kind === "line") {
      if (el.startBinding) addBound(el.startBinding.elementId, { id: el.id, type: "arrow" });
      if (el.endBinding) addBound(el.endBinding.elementId, { id: el.id, type: "arrow" });
    }
  }

  for (const el of doc.elements) {
    const local = getElementLocalBounds(el);
    switch (el.kind) {
      case "frame": {
        const fc = resolveFrameVisualColors(el, isDark);
        outElements.push({
          ...makeBase(el, local),
          type: "rectangle",
          strokeColor: fc.stroke,
          backgroundColor: fc.fill,
          fillStyle: "solid",
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          roundness: el.cornerStyle === "sharp" ? null : { type: 3 },
        });
        if (el.title?.trim()) {
          outElements.push({
            id: `${el.id}-title`,
            type: "text",
            x: local.x + 12,
            y: local.y + 8,
            width: Math.max(60, local.width - 24),
            height: 20,
            angle: 0,
            strokeColor: fc.title,
            backgroundColor: "transparent",
            fillStyle: "solid",
            strokeWidth: 2,
            strokeStyle: "solid",
            roughness,
            opacity: Math.round(el.opacity * 100),
            groupIds: el.groupIds ?? [],
            locked: Boolean(el.locked),
            text: el.title.trim(),
            originalText: el.title.trim(),
            fontSize: 14,
            fontFamily: mapFontFamilyToExcalidraw(preset === "hand-drawn" ? "hand" : "sans"),
            textAlign: "left",
            verticalAlign: "top",
            containerId: null,
            lineHeight: 1.25,
            isDeleted: false,
            seed: 1,
            version: 1,
            versionNonce: 1,
            updated: now,
          });
        }
        break;
      }
      case "box": {
        const vc = resolveBoxVisualColors(el, isDark, preset);
        const bound = [...(boundMap.get(el.id) ?? [])];
        let textChild: ExcalidrawRawElement | null = null;
        const combinedText = [el.boundText?.text.trim(), el.sublabel?.trim()]
          .filter(Boolean)
          .join("\n");
        if (combinedText) {
          const textId = `${el.id}-text`;
          bound.push({ id: textId, type: "text" });
          const fs = el.boundText?.fontSize ?? 16;
          textChild = {
            id: textId,
            type: "text",
            x: local.x + 8,
            y: local.y + local.height / 2 - fs * 0.65,
            width: Math.max(20, local.width - 16),
            height: fs * 1.35,
            angle: el.rotation,
            strokeColor: vc.text,
            backgroundColor: "transparent",
            fillStyle: "solid",
            strokeWidth: 2,
            strokeStyle: "solid",
            roughness,
            opacity: Math.round(el.opacity * 100),
            groupIds: el.groupIds ?? [],
            locked: Boolean(el.locked),
            text: combinedText,
            originalText: combinedText,
            fontSize: fs,
            fontFamily: mapFontFamilyToExcalidraw(
              el.boundText?.fontFamily ?? (preset === "hand-drawn" ? "hand" : "sans"),
            ),
            textAlign: el.boundText?.align ?? "center",
            verticalAlign: "middle",
            containerId: el.id,
            lineHeight: 1.25,
            isDeleted: false,
            seed: Math.floor(Math.random() * 1_000_000_000),
            version: 1,
            versionNonce: 1,
            updated: now,
          };
        }
        outElements.push({
          ...makeBase(el, local),
          type:
            el.shape === "ellipse" ? "ellipse" : el.shape === "diamond" ? "diamond" : "rectangle",
          strokeColor: vc.stroke,
          backgroundColor: el.fillMode === "none" ? "transparent" : vc.fill,
          fillStyle: mapFillToExcalidraw(el.fillMode),
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          roundness: el.cornerStyle === "sharp" ? null : { type: 3 },
          boundElements: bound,
        });
        if (textChild) outElements.push(textChild);
        break;
      }
      case "line": {
        const pts = getLinePoints(el);
        const origin = pts[0];
        const relPts = pts.map((p) => [p.x - origin.x, p.y - origin.y]);
        const heads = getLineArrowheads(el);
        const bound: { id: string; type: string }[] = [];
        let labelChild: ExcalidrawRawElement | null = null;
        if (el.label?.text.trim()) {
          const textId = `${el.id}-label`;
          bound.push({ id: textId, type: "text" });
          const mid = getLineLabelCenter(el, pts);
          const fs = el.label.fontSize ?? 16;
          labelChild = {
            id: textId,
            type: "text",
            x: mid.x - 40,
            y: mid.y - fs * 0.65,
            width: 80,
            height: fs * 1.35,
            angle: 0,
            strokeColor: el.label.color ?? el.color,
            backgroundColor: "transparent",
            fillStyle: "solid",
            strokeWidth: 2,
            strokeStyle: "solid",
            roughness: 0,
            opacity: Math.round(el.opacity * 100),
            groupIds: el.groupIds ?? [],
            locked: Boolean(el.locked),
            text: el.label.text,
            originalText: el.label.text,
            fontSize: fs,
            fontFamily: mapFontFamilyToExcalidraw(el.label.fontFamily),
            textAlign: "center",
            verticalAlign: "middle",
            containerId: el.id,
            lineHeight: 1.25,
            isDeleted: false,
            seed: Math.floor(Math.random() * 1_000_000_000),
            version: 1,
            versionNonce: 1,
            updated: now,
          };
        }
        outElements.push({
          ...makeBase(el, { x: origin.x, y: origin.y, width: local.width, height: local.height }),
          type: el.shape === "arrow" ? "arrow" : "line",
          strokeColor: el.color,
          backgroundColor: "transparent",
          fillStyle: "solid",
          strokeWidth: el.strokeWidth,
          strokeStyle: el.strokeStyle,
          points: relPts,
          elbowed: el.arrowType === "elbow",
          roundness: el.arrowType === "curved" ? { type: 2 } : null,
          startArrowhead: mapArrowheadToExcalidraw(heads.start),
          endArrowhead: mapArrowheadToExcalidraw(heads.end),
          startBinding: el.startBinding
            ? { elementId: el.startBinding.elementId, focus: 0, gap: el.startBinding.gap }
            : null,
          endBinding: el.endBinding
            ? { elementId: el.endBinding.elementId, focus: 0, gap: el.endBinding.gap }
            : null,
          boundElements: bound,
        });
        if (labelChild) outElements.push(labelChild);
        break;
      }
      case "stroke": {
        if (el.points.length === 0) break;
        const originX = el.points[0][0];
        const originY = el.points[0][1];
        outElements.push({
          ...makeBase(el, { x: originX, y: originY, width: local.width, height: local.height }),
          type: "freedraw",
          strokeColor: el.color,
          backgroundColor: el.fillColor ?? "transparent",
          fillStyle: el.fillMode ? mapFillToExcalidraw(el.fillMode) : "solid",
          strokeWidth: el.size,
          strokeStyle: "solid",
          points: el.points.map(([x, y]) => [x - originX, y - originY]),
          pressures: el.points.map(([, , p]) => p),
          simulatePressure: false,
        });
        break;
      }
      case "text": {
        outElements.push({
          ...makeBase(el, local),
          type: "text",
          strokeColor: el.color,
          backgroundColor: "transparent",
          fillStyle: "solid",
          strokeWidth: 2,
          strokeStyle: "solid",
          text: el.text,
          originalText: el.text,
          fontSize: el.fontSize,
          fontFamily: mapFontFamilyToExcalidraw(el.fontFamily),
          textAlign: el.align ?? "left",
          verticalAlign: "top",
          containerId: null,
          lineHeight: 1.25,
        });
        break;
      }
      case "callout": {
        const textId = `${el.id}-num`;
        const light = colorLuminance(el.color) > 0.6;
        outElements.push({
          ...makeBase(el, {
            x: el.x - el.radius,
            y: el.y - el.radius,
            width: el.radius * 2,
            height: el.radius * 2,
          }),
          type: "ellipse",
          strokeColor: el.color,
          backgroundColor: el.color,
          fillStyle: "solid",
          strokeWidth: 2,
          strokeStyle: "solid",
          boundElements: [{ id: textId, type: "text" }],
        });
        outElements.push({
          id: textId,
          type: "text",
          x: el.x - el.radius * 0.5,
          y: el.y - el.radius * 0.6,
          width: el.radius,
          height: el.radius * 1.2,
          angle: 0,
          strokeColor: light ? "#111111" : "#ffffff",
          backgroundColor: "transparent",
          fillStyle: "solid",
          strokeWidth: 2,
          strokeStyle: "solid",
          roughness: 0,
          opacity: 100,
          groupIds: el.groupIds ?? [],
          locked: Boolean(el.locked),
          text: String(el.number),
          originalText: String(el.number),
          fontSize: Math.round(el.radius),
          fontFamily: 2,
          textAlign: "center",
          verticalAlign: "middle",
          containerId: el.id,
          lineHeight: 1.2,
          isDeleted: false,
          seed: 1,
          version: 1,
          versionNonce: 1,
          updated: now,
        });
        break;
      }
      case "image": {
        const fileId = `file-${el.id}`;
        files[fileId] = {
          id: fileId,
          mimeType: "image/png",
          dataURL: el.src,
          created: now,
        };
        outElements.push({
          ...makeBase(el, local),
          type: "image",
          fileId,
          status: "saved",
          scale: [1, 1],
        });
        break;
      }
      case "redact":
      case "spotlight":
        // 隐私打码与聚光灯为 moc 专属标注图元，导出为占位矩形保留坐标范围
        outElements.push({
          ...makeBase(el, local),
          type: "rectangle",
          strokeColor: el.kind === "redact" ? "#27272a" : "#ffffff",
          backgroundColor: el.kind === "redact" ? "#27272a" : "transparent",
          fillStyle: "solid",
          strokeWidth: 2,
          strokeStyle: el.kind === "spotlight" ? "dashed" : "solid",
        });
        break;
    }
  }

  const payload: ExcalidrawFilePayload = {
    type: "excalidraw",
    version: 2,
    source: "moc-sketch",
    elements: outElements,
    appState: {
      viewBackgroundColor:
        doc.background === "transparent" ? "transparent" : resolveCanvasBgHex(doc),
      gridSize: doc.background === "grid" ? 20 : null,
    },
    files,
  };
  return JSON.stringify(payload, null, 2);
}

/** 导入 `.excalidraw` 或 `.moc-sketch.json` 文件并还原为可编辑 SketchDocument。 */
export function importSketchFromJson(rawJson: string): SketchDocument {
  const parsed = JSON.parse(rawJson) as Record<string, unknown>;

  // 1. 原生 moc SketchDocument
  if (parsed.version === 1 && Array.isArray(parsed.elements) && typeof parsed.width === "number") {
    return parsed as unknown as SketchDocument;
  }

  // 2. 标准 Excalidraw v2 文件
  if (parsed.type === "excalidraw" && Array.isArray(parsed.elements)) {
    const rawEls = parsed.elements as ExcalidrawRawElement[];
    const files = (parsed.files as Record<string, { dataURL?: string }> | undefined) ?? {};
    const appState = (parsed.appState as Record<string, unknown> | undefined) ?? {};
    const bgHex =
      typeof appState.viewBackgroundColor === "string" ? appState.viewBackgroundColor : "#ffffff";

    // 先把绑定文字（含 containerId 的 text 元素）按容器 ID 索引
    const boundTextByContainer = new Map<string, ExcalidrawRawElement>();
    for (const raw of rawEls) {
      if (raw.isDeleted) continue;
      if (raw.type === "text" && typeof raw.containerId === "string" && raw.containerId) {
        boundTextByContainer.set(raw.containerId, raw);
      }
    }

    const elements: SketchElement[] = [];
    for (const raw of rawEls) {
      if (raw.isDeleted) continue;
      const id = typeof raw.id === "string" ? raw.id : nanoid();
      const x = typeof raw.x === "number" ? raw.x : 0;
      const y = typeof raw.y === "number" ? raw.y : 0;
      const width = typeof raw.width === "number" ? raw.width : 100;
      const height = typeof raw.height === "number" ? raw.height : 60;
      const rotation = typeof raw.angle === "number" ? raw.angle : 0;
      const opacity =
        typeof raw.opacity === "number" ? Math.max(0.05, Math.min(1, raw.opacity / 100)) : 1;
      const locked = Boolean(raw.locked);
      const groupIds =
        Array.isArray(raw.groupIds) && raw.groupIds.length > 0
          ? raw.groupIds.filter((g): g is string => typeof g === "string")
          : undefined;
      const color = typeof raw.strokeColor === "string" ? raw.strokeColor : "#111111";
      const bgColor = typeof raw.backgroundColor === "string" ? raw.backgroundColor : "transparent";
      const strokeWidth = typeof raw.strokeWidth === "number" ? Math.max(1, raw.strokeWidth) : 2;
      const strokeStyle: StrokeStyle =
        raw.strokeStyle === "dashed" || raw.strokeStyle === "dotted" ? raw.strokeStyle : "solid";

      if (raw.type === "frame") {
        const frame: FrameElement = {
          id,
          kind: "frame",
          x,
          y,
          width: Math.max(40, Math.abs(width)),
          height: Math.max(40, Math.abs(height)),
          title: typeof raw.name === "string" ? raw.name : undefined,
          color: color || "#a1a1aa",
          fillColor: bgColor !== "transparent" ? bgColor : undefined,
          strokeWidth,
          strokeStyle: strokeStyle === "solid" ? "dashed" : strokeStyle,
          cornerStyle: "round",
          rotation,
          opacity,
          locked,
          groupIds,
        };
        elements.push(frame);
      } else if (raw.type === "rectangle" || raw.type === "ellipse" || raw.type === "diamond") {
        const fillStyle = raw.fillStyle;
        const fillMode: FillMode =
          bgColor === "transparent"
            ? "none"
            : fillStyle === "hachure"
              ? "hachure"
              : fillStyle === "cross-hatch"
                ? "cross-hatch"
                : "solid";
        const btRaw = boundTextByContainer.get(id);
        const box: BoxShapeElement = {
          id,
          kind: "box",
          shape: raw.type === "ellipse" ? "ellipse" : raw.type === "diamond" ? "diamond" : "rect",
          x,
          y,
          width: Math.max(4, Math.abs(width)),
          height: Math.max(4, Math.abs(height)),
          color,
          fillColor: bgColor !== "transparent" ? bgColor : undefined,
          strokeWidth,
          fillMode,
          strokeStyle,
          cornerStyle: raw.roundness ? "round" : "sharp",
          rotation,
          opacity,
          locked,
          groupIds,
          boundText: btRaw
            ? {
                text: String(btRaw.text ?? ""),
                color: typeof btRaw.strokeColor === "string" ? btRaw.strokeColor : color,
                fontSize: typeof btRaw.fontSize === "number" ? btRaw.fontSize : 20,
                fontFamily: mapFontFamilyFromExcalidraw(btRaw.fontFamily),
                align:
                  btRaw.textAlign === "left" || btRaw.textAlign === "right"
                    ? btRaw.textAlign
                    : "center",
              }
            : undefined,
        };
        elements.push(box);
      } else if (raw.type === "arrow" || raw.type === "line") {
        const rawPts = Array.isArray(raw.points)
          ? (raw.points as number[][])
          : [
              [0, 0],
              [width, height],
            ];
        const absPts: Point[] = rawPts.map((pt) => ({
          x: x + (Number(pt[0]) || 0),
          y: y + (Number(pt[1]) || 0),
        }));
        if (absPts.length < 2) absPts.push({ x: x + width, y: y + height });
        const btRaw = boundTextByContainer.get(id);
        const sb = raw.startBinding as { elementId?: string; gap?: number } | null | undefined;
        const eb = raw.endBinding as { elementId?: string; gap?: number } | null | undefined;
        const arrowType: ArrowType = raw.elbowed ? "elbow" : raw.roundness ? "curved" : "sharp";
        const line: LineElement = withLinePoints(
          {
            id,
            kind: "line",
            shape: raw.type === "arrow" ? "arrow" : "line",
            x1: absPts[0].x,
            y1: absPts[0].y,
            x2: absPts[absPts.length - 1].x,
            y2: absPts[absPts.length - 1].y,
            arrowType,
            startArrowhead: mapArrowheadFromExcalidraw(raw.startArrowhead),
            endArrowhead:
              raw.endArrowhead !== undefined
                ? mapArrowheadFromExcalidraw(raw.endArrowhead)
                : raw.type === "arrow"
                  ? "arrow"
                  : "none",
            startBinding: sb?.elementId
              ? { elementId: sb.elementId, anchor: { x: 0, y: 0 }, gap: sb.gap ?? 6 }
              : null,
            endBinding: eb?.elementId
              ? { elementId: eb.elementId, anchor: { x: 0, y: 0 }, gap: eb.gap ?? 6 }
              : null,
            label: btRaw
              ? {
                  text: String(btRaw.text ?? ""),
                  color: typeof btRaw.strokeColor === "string" ? btRaw.strokeColor : color,
                  fontSize: typeof btRaw.fontSize === "number" ? btRaw.fontSize : 16,
                  fontFamily: mapFontFamilyFromExcalidraw(btRaw.fontFamily),
                }
              : undefined,
            color,
            strokeWidth,
            strokeStyle,
            rotation,
            opacity,
            locked,
            groupIds,
          },
          absPts,
        );
        elements.push(line);
      } else if (raw.type === "freedraw") {
        const rawPts = Array.isArray(raw.points) ? (raw.points as number[][]) : [];
        const pressures = Array.isArray(raw.pressures) ? (raw.pressures as number[]) : [];
        const pts: StrokePoint[] = rawPts.map((pt, i) => [
          x + (Number(pt[0]) || 0),
          y + (Number(pt[1]) || 0),
          typeof pressures[i] === "number" ? pressures[i] : 0.5,
        ]);
        if (pts.length > 0) {
          const stroke: FreehandElement = {
            id,
            kind: "stroke",
            brush: "pen",
            color,
            size: Math.max(2, strokeWidth * 2),
            points: pts,
            fillColor: bgColor !== "transparent" ? bgColor : undefined,
            fillMode: bgColor !== "transparent" ? "solid" : "none",
            rotation,
            opacity,
            locked,
            groupIds,
          };
          elements.push(stroke);
        }
      } else if (raw.type === "text") {
        if (typeof raw.containerId === "string" && raw.containerId) continue;
        const textEl: TextElement = {
          id,
          kind: "text",
          x,
          y,
          text: String(raw.text ?? ""),
          color,
          fontSize: typeof raw.fontSize === "number" ? raw.fontSize : 20,
          pill: false,
          fontFamily: mapFontFamilyFromExcalidraw(raw.fontFamily),
          align: raw.textAlign === "center" || raw.textAlign === "right" ? raw.textAlign : "left",
          rotation,
          opacity,
          locked,
          groupIds,
        };
        elements.push(textEl);
      } else if (raw.type === "image" && typeof raw.fileId === "string") {
        const fileEntry = files[raw.fileId];
        if (fileEntry?.dataURL) {
          const imgEl: ImageElement = {
            id,
            kind: "image",
            x,
            y,
            width: Math.max(16, Math.abs(width)),
            height: Math.max(16, Math.abs(height)),
            src: fileEntry.dataURL,
            naturalWidth: Math.max(16, Math.round(Math.abs(width))),
            naturalHeight: Math.max(16, Math.round(Math.abs(height))),
            rotation,
            opacity,
            locked,
            groupIds,
          };
          elements.push(imgEl);
        }
      }
    }

    const isDark = bgHex !== "transparent" && colorLuminance(bgHex) < 0.35;
    return {
      version: 1,
      canvasMode: "infinite",
      width: 1200,
      height: 1200,
      background:
        bgHex === "transparent"
          ? "transparent"
          : isDark
            ? "dark"
            : appState.gridSize
              ? "grid"
              : "white",
      backgroundColor:
        bgHex !== "transparent" && bgHex !== "#ffffff" && bgHex !== "#18181b" ? bgHex : undefined,
      backgroundImage: null,
      elements,
    };
  }

  throw new Error("Unsupported sketch JSON format");
}

// ============================================================================
// 本地自动草稿恢复（localStorage 防刷新丢失）
// ============================================================================

const DRAFT_STORAGE_PREFIX = "moc-sketch-draft-v1:";
const MAX_DRAFT_CHARS = 1_600_000;

export type SavedSketchDraft = {
  savedAt: number;
  document: SketchDocument;
};

export function saveSketchDraft(scope: "chat" | "playground", doc: SketchDocument): void {
  if (typeof window === "undefined") return;
  try {
    if (doc.elements.length === 0 && !doc.backgroundImage) {
      window.localStorage.removeItem(`${DRAFT_STORAGE_PREFIX}${scope}`);
      return;
    }
    const serialized = JSON.stringify({
      savedAt: Date.now(),
      document: doc,
    } satisfies SavedSketchDraft);
    if (serialized.length > MAX_DRAFT_CHARS) return;
    window.localStorage.setItem(`${DRAFT_STORAGE_PREFIX}${scope}`, serialized);
  } catch {
    // 隐私模式或存储配额已满时静默忽略，不影响主编辑流程
  }
}

export function loadSketchDraft(scope: "chat" | "playground"): SavedSketchDraft | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.localStorage.getItem(`${DRAFT_STORAGE_PREFIX}${scope}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as SavedSketchDraft;
    if (
      parsed &&
      typeof parsed.savedAt === "number" &&
      parsed.document?.version === 1 &&
      Array.isArray(parsed.document.elements)
    ) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

export function clearSketchDraft(scope: "chat" | "playground"): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.removeItem(`${DRAFT_STORAGE_PREFIX}${scope}`);
  } catch {
    // ignore
  }
}
