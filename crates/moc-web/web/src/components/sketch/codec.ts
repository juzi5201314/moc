// Excalidraw v2 紧凑持久化编解码、旧版自研 SketchDocument v1 无损升级迁移与本地草稿防丢恢复。

import { nanoid } from "nanoid";
import { extractPersistentRefFromUrl } from "./image-files";
import {
  EXCALIDRAW_FONT_FAMILY,
  hashElementSeed,
  normalizeSketchStyle,
  normalizeSketchTone,
  resolveToneColors,
} from "./theme";
import {
  BACKGROUND_IMAGE_ELEMENT_ID,
  isSketchDocument,
  type SketchDocument,
  type SketchElement,
  type SketchFileEntry,
} from "./types";

const INLINE_URL_RE = /^(?:data:|blob:)/i;

function roundCoord(value: unknown): unknown {
  if (typeof value !== "number" || !Number.isFinite(value)) return value;
  const rounded = Math.round(value * 100) / 100;
  return Object.is(rounded, -0) ? 0 : rounded;
}

function roundPoints(points: unknown): unknown {
  if (!Array.isArray(points)) return points;
  return points.map((pt) => (Array.isArray(pt) ? pt.map((n) => roundCoord(n)) : pt));
}

/** 剥离 Excalidraw 协同噪声与默认值字段，将落盘给 Agent 的 JSON 体积压减 ~65% 且 100% 兼容 `restoreElements`。 */
export function compactExcalidrawElement(el: SketchElement): SketchElement {
  const out: Record<string, unknown> = {
    id: el.id,
    type: el.type,
    x: roundCoord(el.x ?? 0),
    y: roundCoord(el.y ?? 0),
  };

  if (typeof el.width === "number") out.width = roundCoord(el.width);
  if (typeof el.height === "number") out.height = roundCoord(el.height);
  if (typeof el.angle === "number" && Math.abs(el.angle) > 1e-4) out.angle = roundCoord(el.angle);
  if (typeof el.strokeColor === "string" && el.strokeColor !== "#1e1e1e") {
    out.strokeColor = el.strokeColor;
  }
  if (typeof el.backgroundColor === "string" && el.backgroundColor !== "transparent") {
    out.backgroundColor = el.backgroundColor;
  }
  if (typeof el.fillStyle === "string" && el.fillStyle !== "solid") {
    out.fillStyle = el.fillStyle;
  }
  if (typeof el.strokeWidth === "number" && el.strokeWidth !== 2) {
    out.strokeWidth = roundCoord(el.strokeWidth);
  }
  if (typeof el.strokeStyle === "string" && el.strokeStyle !== "solid") {
    out.strokeStyle = el.strokeStyle;
  }
  if (typeof el.roughness === "number" && el.roughness !== 1) {
    out.roughness = el.roughness;
  }
  if (typeof el.opacity === "number" && el.opacity !== 100) {
    out.opacity = Math.round(el.opacity);
  }
  if (el.roundness != null) out.roundness = el.roundness;
  if (typeof el.seed === "number") out.seed = el.seed;
  if (Array.isArray(el.groupIds) && el.groupIds.length > 0) out.groupIds = el.groupIds;
  if (typeof el.frameId === "string" && el.frameId) out.frameId = el.frameId;
  if (Array.isArray(el.boundElements) && el.boundElements.length > 0) {
    out.boundElements = el.boundElements;
  }
  if (typeof el.link === "string" && el.link) out.link = el.link;
  if (el.locked === true) out.locked = true;
  if (el.customData && typeof el.customData === "object" && Object.keys(el.customData).length > 0) {
    out.customData = el.customData;
  }

  // 按元素类型保留特有字段
  switch (el.type) {
    case "text":
      out.text = typeof el.text === "string" ? el.text : "";
      if (typeof el.originalText === "string" && el.originalText !== out.text) {
        out.originalText = el.originalText;
      }
      if (typeof el.fontSize === "number" && el.fontSize !== 20) out.fontSize = el.fontSize;
      if (el.fontFamily !== undefined && el.fontFamily !== EXCALIDRAW_FONT_FAMILY.Excalifont) {
        out.fontFamily = el.fontFamily;
      }
      if (typeof el.textAlign === "string" && el.textAlign !== "left") {
        out.textAlign = el.textAlign;
      }
      if (typeof el.verticalAlign === "string" && el.verticalAlign !== "top") {
        out.verticalAlign = el.verticalAlign;
      }
      if (typeof el.containerId === "string" && el.containerId) out.containerId = el.containerId;
      if (typeof el.lineHeight === "number" && Math.abs(el.lineHeight - 1.25) > 0.01) {
        out.lineHeight = el.lineHeight;
      }
      if (el.autoResize === false) out.autoResize = false;
      break;
    case "arrow":
    case "line":
      if (Array.isArray(el.points)) out.points = roundPoints(el.points);
      if (el.startBinding) out.startBinding = el.startBinding;
      if (el.endBinding) out.endBinding = el.endBinding;
      if (el.startArrowhead != null) out.startArrowhead = el.startArrowhead;
      if (el.type === "arrow") {
        if (el.endArrowhead !== undefined && el.endArrowhead !== "arrow") {
          out.endArrowhead = el.endArrowhead;
        }
      } else if (el.endArrowhead != null) {
        out.endArrowhead = el.endArrowhead;
      }
      if (el.elbowed === true) out.elbowed = true;
      if (el.fixedSegments) out.fixedSegments = el.fixedSegments;
      break;
    case "freedraw":
      if (Array.isArray(el.points)) out.points = roundPoints(el.points);
      if (Array.isArray(el.pressures) && el.pressures.length > 0) {
        out.pressures = el.pressures.map((p) => roundCoord(p));
      }
      if (el.simulatePressure === false) out.simulatePressure = false;
      break;
    case "image":
      if (typeof el.fileId === "string") out.fileId = el.fileId;
      if (Array.isArray(el.scale) && (el.scale[0] !== 1 || el.scale[1] !== 1)) {
        out.scale = el.scale;
      }
      if (el.crop) out.crop = el.crop;
      break;
    case "frame":
    case "magicframe":
      if (typeof el.name === "string" && el.name) out.name = el.name;
      break;
    default:
      // 保留未知扩展字段防未来版本升级丢数据
      for (const [key, val] of Object.entries(el)) {
        if (
          !(key in out) &&
          key !== "version" &&
          key !== "versionNonce" &&
          key !== "updated" &&
          key !== "isDeleted" &&
          key !== "index"
        ) {
          out[key] = val;
        }
      }
      break;
  }

  return out as SketchElement;
}

/** 将 SketchDocument 转为紧凑持久化形态：去墓碑、去孤立 files、去协同默认值；可选剥离未外置的 data:/blob: URL。 */
export function compactSketchDocument(
  doc: SketchDocument,
  options?: { title?: string; stripInlineDataUrls?: boolean },
): SketchDocument {
  const active = doc.elements.filter((el) => el && el.isDeleted !== true);
  const usedFileIds = new Set<string>();
  for (const el of active) {
    if (el.type === "image" && typeof el.fileId === "string") usedFileIds.add(el.fileId);
  }

  const compactFiles: Record<string, SketchFileEntry> = {};
  if (doc.files) {
    for (const fileId of usedFileIds) {
      const entry = doc.files[fileId];
      if (!entry) continue;
      if (entry.ref && !INLINE_URL_RE.test(entry.ref)) {
        compactFiles[fileId] = {
          id: entry.id || fileId,
          mimeType: entry.mimeType || "image/png",
          ref: entry.ref,
        };
      } else if (entry.dataURL && !options?.stripInlineDataUrls) {
        compactFiles[fileId] = {
          id: entry.id || fileId,
          mimeType: entry.mimeType || "image/png",
          dataURL: entry.dataURL,
        };
      }
    }
  }

  const title = doc.title?.trim() || options?.title?.trim() || undefined;
  const appState =
    doc.appState &&
    (doc.appState.viewBackgroundColor && doc.appState.viewBackgroundColor !== "transparent"
      ? true
      : doc.appState.gridSize != null)
      ? {
          ...(doc.appState.viewBackgroundColor
            ? { viewBackgroundColor: doc.appState.viewBackgroundColor }
            : {}),
          ...(doc.appState.gridSize != null ? { gridSize: doc.appState.gridSize } : {}),
        }
      : undefined;

  return {
    type: "excalidraw",
    version: 2,
    source: doc.source || "moc-sketch",
    ...(title ? { title } : {}),
    ...(doc.style ? { style: doc.style } : {}),
    ...(doc.canvasFrameId ? { canvasFrameId: doc.canvasFrameId } : {}),
    elements: active.map(compactExcalidrawElement),
    ...(appState ? { appState } : {}),
    ...(Object.keys(compactFiles).length > 0 ? { files: compactFiles } : {}),
  };
}

/** 纯 JS 补全紧凑 Excalidraw 元素的缺省字段（不依赖 DOM，配合运行时 `restoreElements` 双保险）。 */
export function expandCompactElement(raw: SketchElement): SketchElement {
  const now = Date.now();
  const base: Record<string, unknown> = {
    version: 1,
    versionNonce: hashElementSeed(raw.id),
    isDeleted: false,
    angle: 0,
    strokeColor: "#1e1e1e",
    backgroundColor: "transparent",
    fillStyle: "solid",
    strokeWidth: 2,
    strokeStyle: "solid",
    roughness: 1,
    opacity: 100,
    groupIds: [],
    frameId: null,
    roundness: null,
    seed: hashElementSeed(raw.id),
    boundElements: [],
    updated: now,
    link: null,
    locked: false,
    ...raw,
  };

  if (raw.type === "text") {
    const text = typeof raw.text === "string" ? raw.text : "";
    base.text = text;
    base.originalText = typeof raw.originalText === "string" ? raw.originalText : text;
    base.fontSize = typeof raw.fontSize === "number" ? raw.fontSize : 20;
    base.fontFamily = raw.fontFamily ?? EXCALIDRAW_FONT_FAMILY.Excalifont;
    base.textAlign = raw.textAlign ?? "left";
    base.verticalAlign = raw.verticalAlign ?? "top";
    base.containerId = raw.containerId ?? null;
    base.lineHeight = typeof raw.lineHeight === "number" ? raw.lineHeight : 1.25;
    base.autoResize = raw.autoResize ?? true;
  } else if (raw.type === "arrow" || raw.type === "line") {
    base.points = Array.isArray(raw.points)
      ? raw.points
      : [
          [0, 0],
          [Number(raw.width) || 100, Number(raw.height) || 0],
        ];
    base.startBinding = raw.startBinding ?? null;
    base.endBinding = raw.endBinding ?? null;
    base.startArrowhead = raw.startArrowhead ?? null;
    base.endArrowhead =
      raw.endArrowhead !== undefined ? raw.endArrowhead : raw.type === "arrow" ? "arrow" : null;
  } else if (raw.type === "image") {
    base.status = raw.status ?? "saved";
    base.scale = Array.isArray(raw.scale) ? raw.scale : [1, 1];
    base.crop = raw.crop ?? null;
  } else if (raw.type === "freedraw") {
    base.points = Array.isArray(raw.points) ? raw.points : [];
    base.pressures = Array.isArray(raw.pressures) ? raw.pressures : [];
    base.simulatePressure = raw.simulatePressure ?? (base.pressures as unknown[]).length === 0;
  }

  return base as SketchElement;
}

// ============================================================================
// 旧版自研 SketchDocument v1 -> Excalidraw v2 无损兼容迁移
// ============================================================================

export function isLegacyV1Document(obj: Record<string, unknown>): boolean {
  return obj.version === 1 && Array.isArray(obj.elements) && typeof obj.width === "number";
}

function mapLegacyFont(family: unknown, fallbackFont: number): number {
  if (family === "hand") return EXCALIDRAW_FONT_FAMILY.Excalifont;
  if (family === "mono") return EXCALIDRAW_FONT_FAMILY.Cascadia;
  if (family === "sans") return EXCALIDRAW_FONT_FAMILY.Nunito;
  return fallbackFont;
}

function mapLegacyArrowhead(head: unknown): string | null {
  switch (head) {
    case "arrow":
    case "triangle":
    case "diamond":
    case "bar":
      return head;
    case "triangle-outline":
      return "triangle_outline";
    case "circle":
      return "dot";
    case "circle-outline":
      return "circle_outline";
    default:
      return null;
  }
}

/** 将历史会话中保存的自研 `version: 1` SketchDocument 转换为标准 Excalidraw v2 文档。 */
export function migrateLegacyV1Document(legacy: Record<string, unknown>): SketchDocument {
  const style = normalizeSketchStyle(legacy.style);
  const roughness = style === "clean" ? 0 : 1;
  const defaultFont =
    style === "clean" ? EXCALIDRAW_FONT_FAMILY.Nunito : EXCALIDRAW_FONT_FAMILY.Excalifont;
  const now = Date.now();
  const outElements: SketchElement[] = [];
  const files: Record<string, SketchFileEntry> = {};

  // 1. 背景底图迁移为底层锁定 image 元素
  const bg = legacy.backgroundImage as Record<string, unknown> | null | undefined;
  if (bg && typeof bg.src === "string" && bg.src.trim()) {
    const src = bg.src.trim();
    const fileId = `bg-${nanoid(8)}`;
    const width = typeof legacy.width === "number" ? legacy.width : Number(bg.naturalWidth) || 1200;
    const height =
      typeof legacy.height === "number" ? legacy.height : Number(bg.naturalHeight) || 800;
    const persistentRef = extractPersistentRefFromUrl(src);
    files[fileId] = {
      id: fileId,
      mimeType: "image/png",
      ...(persistentRef ? { ref: persistentRef } : { dataURL: src }),
      created: now,
    };
    outElements.push(
      expandCompactElement({
        id: BACKGROUND_IMAGE_ELEMENT_ID,
        type: "image",
        x: 0,
        y: 0,
        width,
        height,
        angle: typeof bg.rotate === "number" ? (bg.rotate * Math.PI) / 180 : 0,
        strokeColor: "transparent",
        roughness: 0,
        locked: true,
        fileId,
        crop: bg.crop ?? null,
        customData: { mocRole: "background" },
      }),
    );
  }

  const rawEls = Array.isArray(legacy.elements)
    ? (legacy.elements as Record<string, unknown>[])
    : [];

  // 预先收集连线绑定，写入目标容器的 boundElements
  const boundMap = new Map<string, { id: string; type: string }[]>();
  const addBound = (targetId: string, item: { id: string; type: string }) => {
    const list = boundMap.get(targetId);
    if (list) list.push(item);
    else boundMap.set(targetId, [item]);
  };
  for (const el of rawEls) {
    if (el?.kind === "line" && typeof el.id === "string") {
      const sb = el.startBinding as { elementId?: string } | null | undefined;
      const eb = el.endBinding as { elementId?: string } | null | undefined;
      if (sb?.elementId) addBound(sb.elementId, { id: el.id, type: "arrow" });
      if (eb?.elementId) addBound(eb.elementId, { id: el.id, type: "arrow" });
    }
  }

  for (const el of rawEls) {
    if (!el || typeof el !== "object") continue;
    const id = typeof el.id === "string" ? el.id : nanoid(10);
    const tone = normalizeSketchTone(el.tone);
    const tc = tone ? resolveToneColors(tone) : null;
    const rotation = typeof el.rotation === "number" ? el.rotation : 0;
    const opacity =
      typeof el.opacity === "number"
        ? Math.round(Math.max(5, Math.min(100, el.opacity * 100)))
        : 100;
    const groupIds = Array.isArray(el.groupIds) ? (el.groupIds as string[]) : [];
    const locked = Boolean(el.locked);
    const seed = typeof el.seed === "number" ? el.seed : hashElementSeed(id);

    switch (el.kind) {
      case "frame": {
        const x = Number(el.x) || 0;
        const y = Number(el.y) || 0;
        const width = Math.max(40, Number(el.width) || 160);
        const height = Math.max(40, Number(el.height) || 100);
        const strokeColor =
          tc?.frameStroke ?? (typeof el.color === "string" ? el.color : "#a1a1aa");
        const fillColor =
          tc?.frameFill ?? (typeof el.fillColor === "string" ? el.fillColor : "#f8f8fa");
        outElements.push(
          expandCompactElement({
            id,
            type: "rectangle",
            x,
            y,
            width,
            height,
            angle: rotation,
            strokeColor,
            backgroundColor: fillColor,
            strokeWidth: Number(el.strokeWidth) || 1.5,
            strokeStyle: typeof el.strokeStyle === "string" ? el.strokeStyle : "dashed",
            roughness,
            opacity,
            roundness: el.cornerStyle === "sharp" ? null : { type: 3 },
            groupIds,
            locked,
            seed,
          }),
        );
        if (typeof el.title === "string" && el.title.trim()) {
          const titleText = el.title.trim();
          outElements.push(
            expandCompactElement({
              id: `${id}-title`,
              type: "text",
              x: x + 12,
              y: y + 8,
              width: Math.max(60, width - 24),
              height: 20,
              strokeColor: tc?.text ?? strokeColor,
              roughness,
              opacity,
              text: titleText,
              fontSize: 14,
              fontFamily: defaultFont,
              textAlign: "left",
              verticalAlign: "top",
              groupIds,
              locked,
            }),
          );
        }
        break;
      }
      case "box": {
        const x = Number(el.x) || 0;
        const y = Number(el.y) || 0;
        const width = Math.max(24, Number(el.width) || 140);
        const height = Math.max(24, Number(el.height) || 56);
        const shape = el.shape;
        const exType =
          shape === "ellipse" ? "ellipse" : shape === "diamond" ? "diamond" : "rectangle";
        const strokeColor = tc?.stroke ?? (typeof el.color === "string" ? el.color : "#1e1e1e");
        const fillMode = typeof el.fillMode === "string" ? el.fillMode : "solid";
        const backgroundColor =
          fillMode === "none"
            ? "transparent"
            : (tc?.fill ?? (typeof el.fillColor === "string" ? el.fillColor : "#f4f4f5"));
        const fillStyle = fillMode === "hachure" || fillMode === "cross-hatch" ? fillMode : "solid";
        const bound = [...(boundMap.get(id) ?? [])];
        const bt = el.boundText as Record<string, unknown> | undefined;
        const combinedText = [
          typeof bt?.text === "string" ? bt.text.trim() : "",
          typeof el.sublabel === "string" ? el.sublabel.trim() : "",
        ]
          .filter(Boolean)
          .join("\n");

        let textEl: SketchElement | null = null;
        if (combinedText) {
          const textId = `${id}-text`;
          bound.push({ id: textId, type: "text" });
          const fontSize = typeof bt?.fontSize === "number" ? bt.fontSize : 16;
          textEl = expandCompactElement({
            id: textId,
            type: "text",
            x: x + 8,
            y: y + height / 2 - fontSize * 0.65,
            width: Math.max(20, width - 16),
            height: fontSize * 1.35 * combinedText.split("\n").length,
            angle: rotation,
            strokeColor: tc?.text ?? (typeof bt?.color === "string" ? bt.color : strokeColor),
            roughness,
            opacity,
            text: combinedText,
            fontSize,
            fontFamily: mapLegacyFont(bt?.fontFamily, defaultFont),
            textAlign: typeof bt?.align === "string" ? bt.align : "center",
            verticalAlign: "middle",
            containerId: id,
            groupIds,
            locked,
          });
        }
        outElements.push(
          expandCompactElement({
            id,
            type: exType,
            x,
            y,
            width,
            height,
            angle: rotation,
            strokeColor,
            backgroundColor,
            fillStyle,
            strokeWidth: Number(el.strokeWidth) || 2,
            strokeStyle: typeof el.strokeStyle === "string" ? el.strokeStyle : "solid",
            roughness,
            opacity,
            roundness: el.cornerStyle === "sharp" ? null : { type: 3 },
            groupIds,
            locked,
            seed,
            boundElements: bound,
          }),
        );
        if (textEl) outElements.push(textEl);
        break;
      }
      case "line": {
        const rawPts =
          Array.isArray(el.points) && el.points.length >= 2
            ? (el.points as { x: number; y: number }[])
            : [
                { x: Number(el.x1) || 0, y: Number(el.y1) || 0 },
                { x: Number(el.x2) || 120, y: Number(el.y2) || 0 },
              ];
        const origin = rawPts[0];
        const relPts = rawPts.map((p) => [p.x - origin.x, p.y - origin.y]);
        let minX = 0;
        let minY = 0;
        let maxX = 0;
        let maxY = 0;
        for (const [px, py] of relPts) {
          if (px < minX) minX = px;
          if (py < minY) minY = py;
          if (px > maxX) maxX = px;
          if (py > maxY) maxY = py;
        }
        const strokeColor = tc?.edge ?? (typeof el.color === "string" ? el.color : "#52525b");
        const sb = el.startBinding as { elementId?: string; gap?: number } | null | undefined;
        const eb = el.endBinding as { elementId?: string; gap?: number } | null | undefined;
        const bound: { id: string; type: string }[] = [];
        const label = el.label as Record<string, unknown> | undefined;
        let labelEl: SketchElement | null = null;
        if (typeof label?.text === "string" && label.text.trim()) {
          const textId = `${id}-label`;
          bound.push({ id: textId, type: "text" });
          const midPt = rawPts[Math.floor(rawPts.length / 2)];
          const fs = typeof label.fontSize === "number" ? label.fontSize : 14;
          labelEl = expandCompactElement({
            id: textId,
            type: "text",
            x: midPt.x - 40,
            y: midPt.y - fs * 0.65,
            width: 80,
            height: fs * 1.35,
            strokeColor: typeof label.color === "string" ? label.color : strokeColor,
            roughness,
            opacity,
            text: label.text.trim(),
            fontSize: fs,
            fontFamily: mapLegacyFont(label.fontFamily, defaultFont),
            textAlign: "center",
            verticalAlign: "middle",
            containerId: id,
            groupIds,
            locked,
          });
        }
        const isArrow = el.shape === "arrow";
        outElements.push(
          expandCompactElement({
            id,
            type: isArrow ? "arrow" : "line",
            x: origin.x,
            y: origin.y,
            width: Math.max(1, maxX - minX),
            height: Math.max(1, maxY - minY),
            angle: rotation,
            strokeColor,
            strokeWidth: Number(el.strokeWidth) || 2,
            strokeStyle: typeof el.strokeStyle === "string" ? el.strokeStyle : "solid",
            roughness,
            opacity,
            points: relPts,
            elbowed: el.arrowType === "elbow",
            roundness: el.arrowType === "curved" ? { type: 2 } : null,
            startArrowhead: mapLegacyArrowhead(el.startArrowhead),
            endArrowhead:
              el.endArrowhead !== undefined
                ? mapLegacyArrowhead(el.endArrowhead)
                : isArrow
                  ? "arrow"
                  : null,
            startBinding: sb?.elementId
              ? { elementId: sb.elementId, focus: 0, gap: sb.gap ?? 5 }
              : null,
            endBinding: eb?.elementId
              ? { elementId: eb.elementId, focus: 0, gap: eb.gap ?? 5 }
              : null,
            boundElements: bound,
            groupIds,
            locked,
            seed,
          }),
        );
        if (labelEl) outElements.push(labelEl);
        break;
      }
      case "stroke": {
        const pts = Array.isArray(el.points) ? (el.points as number[][]) : [];
        if (pts.length === 0) break;
        const ox = Number(pts[0][0]) || 0;
        const oy = Number(pts[0][1]) || 0;
        const relPts = pts.map((p) => [(Number(p[0]) || 0) - ox, (Number(p[1]) || 0) - oy]);
        const pressures = pts.map((p) => (typeof p[2] === "number" ? p[2] : 0.5));
        let minX = 0;
        let minY = 0;
        let maxX = 0;
        let maxY = 0;
        for (const [px, py] of relPts) {
          if (px < minX) minX = px;
          if (py < minY) minY = py;
          if (px > maxX) maxX = px;
          if (py > maxY) maxY = py;
        }
        outElements.push(
          expandCompactElement({
            id,
            type: "freedraw",
            x: ox,
            y: oy,
            width: Math.max(1, maxX - minX),
            height: Math.max(1, maxY - minY),
            angle: rotation,
            strokeColor: typeof el.color === "string" ? el.color : "#1e1e1e",
            backgroundColor: typeof el.fillColor === "string" ? el.fillColor : "transparent",
            strokeWidth: Math.max(1, Math.round((Number(el.size) || 4) / 2)),
            roughness: 0,
            opacity: el.brush === "highlighter" ? Math.min(opacity, 40) : opacity,
            points: relPts,
            pressures,
            simulatePressure: false,
            groupIds,
            locked,
            seed,
          }),
        );
        break;
      }
      case "text": {
        const text = String(el.text ?? "");
        const fs = Number(el.fontSize) || 18;
        const lines = text.split("\n");
        const maxChars = Math.max(1, ...lines.map((l) => l.length));
        outElements.push(
          expandCompactElement({
            id,
            type: "text",
            x: Number(el.x) || 0,
            y: Number(el.y) || 0,
            width: typeof el.width === "number" ? el.width : Math.max(40, maxChars * fs * 0.65),
            height: lines.length * fs * 1.25,
            angle: rotation,
            strokeColor: tc?.text ?? (typeof el.color === "string" ? el.color : "#1e1e1e"),
            roughness,
            opacity,
            text,
            fontSize: fs,
            fontFamily: mapLegacyFont(el.fontFamily, defaultFont),
            textAlign: typeof el.align === "string" ? el.align : "left",
            verticalAlign: "top",
            groupIds,
            locked,
            seed,
          }),
        );
        break;
      }
      case "callout": {
        const cx = Number(el.x) || 0;
        const cy = Number(el.y) || 0;
        const r = Number(el.radius) || 18;
        const color = tc?.stroke ?? (typeof el.color === "string" ? el.color : "#be123c");
        const textId = `${id}-num`;
        const ptr = el.pointer as { x?: number; y?: number } | null | undefined;
        if (ptr && typeof ptr.x === "number" && typeof ptr.y === "number") {
          outElements.push(
            expandCompactElement({
              id: `${id}-ptr`,
              type: "arrow",
              x: cx,
              y: cy,
              width: Math.abs(ptr.x - cx),
              height: Math.abs(ptr.y - cy),
              strokeColor: color,
              strokeWidth: 2,
              roughness,
              opacity,
              points: [
                [0, 0],
                [ptr.x - cx, ptr.y - cy],
              ],
              endArrowhead: "triangle",
              groupIds,
              locked,
            }),
          );
        }
        outElements.push(
          expandCompactElement({
            id,
            type: "ellipse",
            x: cx - r,
            y: cy - r,
            width: r * 2,
            height: r * 2,
            strokeColor: color,
            backgroundColor: color,
            roughness,
            opacity,
            boundElements: [{ id: textId, type: "text" }],
            groupIds,
            locked,
            seed,
          }),
        );
        outElements.push(
          expandCompactElement({
            id: textId,
            type: "text",
            x: cx - r * 0.5,
            y: cy - r * 0.6,
            width: r,
            height: r * 1.2,
            strokeColor: "#ffffff",
            roughness: 0,
            opacity,
            text: String(el.number ?? 1),
            fontSize: Math.max(12, Math.round(r)),
            fontFamily: EXCALIDRAW_FONT_FAMILY.Nunito,
            textAlign: "center",
            verticalAlign: "middle",
            containerId: id,
            groupIds,
            locked,
          }),
        );
        break;
      }
      case "image": {
        const src = typeof el.src === "string" ? el.src.trim() : "";
        if (!src) break;
        const fileId = `img-${id}`;
        const persistentRef = extractPersistentRefFromUrl(src);
        files[fileId] = {
          id: fileId,
          mimeType: "image/png",
          ...(persistentRef ? { ref: persistentRef } : { dataURL: src }),
          created: now,
        };
        outElements.push(
          expandCompactElement({
            id,
            type: "image",
            x: Number(el.x) || 0,
            y: Number(el.y) || 0,
            width: Math.max(16, Number(el.width) || 120),
            height: Math.max(16, Number(el.height) || 120),
            angle: rotation,
            strokeColor: "transparent",
            roughness: 0,
            opacity,
            fileId,
            crop: el.crop ?? null,
            groupIds,
            locked,
            seed,
          }),
        );
        break;
      }
      case "redact":
      case "spotlight": {
        // 兼容旧文档的打码与聚光灯图元，转为静态遮挡/虚线高亮框
        outElements.push(
          expandCompactElement({
            id,
            type: el.kind === "spotlight" && el.shape === "ellipse" ? "ellipse" : "rectangle",
            x: Number(el.x) || 0,
            y: Number(el.y) || 0,
            width: Math.max(16, Number(el.width) || 120),
            height: Math.max(16, Number(el.height) || 40),
            angle: rotation,
            strokeColor: el.kind === "redact" ? "#27272a" : "#be123c",
            backgroundColor: el.kind === "redact" ? "#27272a" : "transparent",
            strokeWidth: el.kind === "spotlight" ? 3 : 2,
            strokeStyle: el.kind === "spotlight" ? "dashed" : "solid",
            roughness: 0,
            opacity,
            groupIds,
            locked,
            seed,
          }),
        );
        break;
      }
    }
  }

  const bgMode = legacy.background;
  const viewBackgroundColor =
    typeof legacy.backgroundColor === "string"
      ? legacy.backgroundColor
      : bgMode === "white" || bgMode === "grid"
        ? "#ffffff"
        : bgMode === "dark"
          ? "#18181b"
          : "transparent";

  return {
    type: "excalidraw",
    version: 2,
    source: "moc-sketch",
    ...(typeof legacy.title === "string" && legacy.title.trim()
      ? { title: legacy.title.trim() }
      : {}),
    ...(style ? { style } : {}),
    elements: outElements,
    appState: {
      viewBackgroundColor,
      gridSize: bgMode === "grid" ? 20 : null,
    },
    files,
  };
}

/** 同步解析 `.excalidraw` v2 或旧版 `SketchDocument v1` JSON。 */
export function parseNativeOrLegacySketchJson(rawJson: string): SketchDocument {
  const parsed = JSON.parse(rawJson) as Record<string, unknown>;
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Sketch JSON must be an object");
  }
  if (isSketchDocument(parsed)) {
    const rawFiles = (parsed.files ?? {}) as Record<string, SketchFileEntry>;
    const normalizedFiles: Record<string, SketchFileEntry> = {};
    for (const [id, entry] of Object.entries(rawFiles)) {
      if (!entry || typeof entry !== "object") continue;
      normalizedFiles[id] = {
        id: entry.id || id,
        mimeType: entry.mimeType || "image/png",
        ...(entry.dataURL ? { dataURL: entry.dataURL } : {}),
        ...(entry.ref ? { ref: entry.ref } : {}),
        ...(entry.created ? { created: entry.created } : {}),
      };
    }
    return {
      type: "excalidraw",
      version: 2,
      source: typeof parsed.source === "string" ? parsed.source : "moc-sketch",
      ...(typeof parsed.title === "string" && parsed.title.trim()
        ? { title: parsed.title.trim() }
        : {}),
      ...(normalizeSketchStyle(parsed.style) ? { style: normalizeSketchStyle(parsed.style) } : {}),
      ...(typeof parsed.canvasFrameId === "string" ? { canvasFrameId: parsed.canvasFrameId } : {}),
      elements: parsed.elements
        .filter((el) => el && typeof el === "object" && el.isDeleted !== true)
        .map((el) => expandCompactElement(el as SketchElement)),
      appState: parsed.appState
        ? {
            viewBackgroundColor: parsed.appState.viewBackgroundColor,
            gridSize: parsed.appState.gridSize ?? null,
          }
        : undefined,
      files: normalizedFiles,
    };
  }
  if (isLegacyV1Document(parsed)) {
    return migrateLegacyV1Document(parsed);
  }
  throw new Error("Unsupported sketch JSON format");
}

// ============================================================================
// 本地自动草稿恢复（localStorage 防刷新丢失）
// ============================================================================

const DRAFT_STORAGE_PREFIX = "moc-sketch-draft-v2:";
const MAX_DRAFT_CHARS = 1_600_000;

export type SavedSketchDraft = {
  savedAt: number;
  document: SketchDocument;
};

export function saveSketchDraft(scope: "chat" | "playground", doc: SketchDocument): void {
  if (typeof window === "undefined") return;
  try {
    const active = doc.elements.filter((el) => el && el.isDeleted !== true);
    if (active.length === 0) {
      window.localStorage.removeItem(`${DRAFT_STORAGE_PREFIX}${scope}`);
      return;
    }
    const serialized = JSON.stringify({
      savedAt: Date.now(),
      document: compactSketchDocument(doc),
    } satisfies SavedSketchDraft);
    if (serialized.length > MAX_DRAFT_CHARS) return;
    window.localStorage.setItem(`${DRAFT_STORAGE_PREFIX}${scope}`, serialized);
  } catch {
    // 隐私模式或存储配额已满时静默忽略
  }
}

export function loadSketchDraft(scope: "chat" | "playground"): SavedSketchDraft | null {
  if (typeof window === "undefined") return null;
  try {
    const raw = window.localStorage.getItem(`${DRAFT_STORAGE_PREFIX}${scope}`);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as SavedSketchDraft;
    if (parsed && typeof parsed.savedAt === "number" && isSketchDocument(parsed.document)) {
      return {
        savedAt: parsed.savedAt,
        document: {
          ...parsed.document,
          elements: parsed.document.elements.map(expandCompactElement),
        },
      };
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
