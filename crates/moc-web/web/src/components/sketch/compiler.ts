// Agent 声明式 SketchSpec 编译器与 elkjs 懒加载自动布局引擎：
// 支持三种输入形态（标准/紧凑 Excalidraw v2、历史 SketchDocument v1、Agent 声明式 SketchSpec），
// 统一编译为 Excalidraw v2 SketchDocument，覆盖自动分组正交排版、自由构图与底图归一化坐标批注。

import type { ELK, ElkExtendedEdge, ElkNode } from "elkjs/lib/elk-api";
import { nanoid } from "nanoid";
import {
  expandCompactElement,
  isLegacyV1Document,
  migrateLegacyV1Document,
  parseNativeOrLegacySketchJson,
} from "./codec";
import {
  extractPersistentRefFromUrl,
  hydrateDocumentFiles,
  type ResolvedImageAsset,
  resolveImageRefToDataUrl,
} from "./image-files";
import {
  EXCALIDRAW_FONT_FAMILY,
  hashElementSeed,
  normalizeSketchStyle,
  normalizeSketchTone,
  resolveToneColors,
  type SketchStylePreset,
  type SketchTone,
  stylePresetDefaults,
} from "./theme";
import {
  BACKGROUND_IMAGE_ELEMENT_ID,
  fitBackgroundCanvasSize,
  isSketchDocument,
  type Point,
  type SketchDocument,
  type SketchElement,
  type SketchFileEntry,
} from "./types";

export type LayoutDirection = "TB" | "LR" | "RL" | "BT";

export type SketchSpecGroup = {
  id: string;
  label?: string;
  title?: string;
  tone?: string;
  color?: string;
  fillColor?: string;
  parent?: string;
  dashed?: boolean;
};

export type SketchSpecNode = {
  id: string;
  label?: string;
  text?: string;
  sublabel?: string;
  shape?: string;
  tone?: string;
  color?: string;
  fillColor?: string;
  fillMode?: string;
  strokeStyle?: string;
  cornerStyle?: string;
  strokeWidth?: number;
  fontSize?: number;
  fontFamily?: string;
  group?: string;
  x?: number;
  y?: number;
  w?: number;
  h?: number;
  width?: number;
  height?: number;
};

export type SketchSpecEdge = {
  id?: string;
  from: string;
  to: string;
  label?: string;
  tone?: string;
  color?: string;
  arrow?: string;
  arrowType?: string;
  style?: string;
  strokeStyle?: string;
  strokeWidth?: number;
  startArrow?: string;
  endArrow?: string;
  startArrowhead?: string;
  endArrowhead?: string;
};

export type SketchSpec = {
  title?: string;
  style?: string;
  background?: string;
  backgroundColor?: string;
  backgroundImage?: string | Record<string, unknown> | null;
  coords?: "pixel" | "normalized";
  width?: number;
  height?: number;
  layout?: LayoutDirection;
  spacing?: { node?: number; layer?: number };
  groups?: SketchSpecGroup[];
  nodes?: SketchSpecNode[];
  edges?: SketchSpecEdge[];
  elements?: Record<string, unknown>[];
};

export type ImageAssetResolver = (ref: string) => Promise<ResolvedImageAsset | null>;

export type CompileOptions = {
  sessionId?: string | null;
  defaultStyle?: SketchStylePreset;
  overrideStyle?: SketchStylePreset;
  resolveImage?: ImageAssetResolver;
};

export type CompileResult = {
  document: SketchDocument;
  /** 若输入包含未解析的外部图片引用，附带非致命提示。 */
  warning?: string;
};

/** 懒加载 elkjs 单例（独立分包，不进首屏 bundle）。 */
let elkPromise: Promise<ELK> | null = null;
async function getElk(): Promise<ELK> {
  if (!elkPromise) {
    elkPromise = import("elkjs/lib/elk.bundled.js").then((mod) => {
      const Ctor = (mod.default ?? mod) as unknown as new () => ELK;
      return new Ctor();
    });
  }
  return elkPromise;
}

function num(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function optNum(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

function parseLayoutDirection(raw: unknown): LayoutDirection | undefined {
  if (typeof raw !== "string") return undefined;
  const s = raw.trim().toUpperCase();
  if (s === "TB" || s === "TD" || s === "DOWN") return "TB";
  if (s === "LR" || s === "RIGHT") return "LR";
  if (s === "RL" || s === "LEFT") return "RL";
  if (s === "BT" || s === "UP") return "BT";
  return undefined;
}

function elkDirection(dir: LayoutDirection): string {
  switch (dir) {
    case "LR":
      return "RIGHT";
    case "RL":
      return "LEFT";
    case "BT":
      return "UP";
    default:
      return "DOWN";
  }
}

function parseExcalidrawShape(raw: unknown): "rectangle" | "ellipse" | "diamond" {
  if (typeof raw !== "string") return "rectangle";
  const s = raw.trim().toLowerCase();
  if (s === "ellipse" || s === "circle" || s === "oval") return "ellipse";
  if (s === "diamond") return "diamond";
  return "rectangle";
}

function parseStrokeStyle(raw: unknown, fallback: "solid" | "dashed" | "dotted" = "solid") {
  return raw === "dashed" || raw === "dotted" || raw === "solid" ? raw : fallback;
}

function parseFillStyle(raw: unknown): "solid" | "hachure" | "cross-hatch" {
  if (raw === "hachure" || raw === "cross-hatch") return raw;
  return "solid";
}

function parseArrowhead(raw: unknown, fallback: string | null): string | null {
  if (raw === undefined) return fallback;
  if (raw === null || raw === "none") return null;
  if (typeof raw !== "string") return fallback;
  switch (raw) {
    case "arrow":
    case "triangle":
    case "triangle_outline":
    case "dot":
    case "circle_outline":
    case "diamond":
    case "diamond_outline":
    case "bar":
      return raw;
    case "triangle-outline":
      return "triangle_outline";
    case "circle":
      return "dot";
    case "circle-outline":
      return "circle_outline";
    default:
      return fallback;
  }
}

function parseFontFamily(raw: unknown, fallback: number): number {
  if (typeof raw === "number") return raw;
  if (raw === "hand") return EXCALIDRAW_FONT_FAMILY.Excalifont;
  if (raw === "mono") return EXCALIDRAW_FONT_FAMILY.Cascadia;
  if (raw === "sans") return EXCALIDRAW_FONT_FAMILY.Nunito;
  return fallback;
}

/** 确定性字符宽度估算（兼顾 CJK 全角与拉丁半角），无 DOM 依赖且避免文字在容器内溢出。 */
function estimateCharWidth(ch: string, fontSize: number): number {
  const code = ch.codePointAt(0) ?? 32;
  if (
    (code >= 0x2e80 && code <= 0x9fff) ||
    (code >= 0xac00 && code <= 0xd7af) ||
    (code >= 0xf900 && code <= 0xfaff) ||
    (code >= 0xff00 && code <= 0xffef)
  ) {
    return fontSize * 1.04;
  }
  if (ch === " ") return fontSize * 0.34;
  if ("ilI1.,:;|!'`".includes(ch)) return fontSize * 0.36;
  if ("MWmw@#%&".includes(ch)) return fontSize * 0.78;
  return fontSize * 0.58;
}

function measureTextBlock(
  text: string,
  fontSize: number,
  maxWidth?: number,
): { lines: string[]; maxLineWidth: number; height: number; lineHeight: number } {
  const lineHeight = fontSize * 1.25;
  const paragraphs = (text || " ").split("\n");
  const lines: string[] = [];
  let maxLineWidth = 0;

  for (const para of paragraphs) {
    if (!maxWidth || para.length === 0) {
      let w = 0;
      for (const ch of para) w += estimateCharWidth(ch, fontSize);
      lines.push(para);
      if (w > maxLineWidth) maxLineWidth = w;
      continue;
    }
    let cur = "";
    let curW = 0;
    for (const ch of para) {
      const cw = estimateCharWidth(ch, fontSize);
      if (cur && curW + cw > maxWidth) {
        lines.push(cur.trimEnd());
        if (curW > maxLineWidth) maxLineWidth = curW;
        cur = ch === " " ? "" : ch;
        curW = ch === " " ? 0 : cw;
      } else {
        cur += ch;
        curW += cw;
      }
    }
    lines.push(cur);
    if (curW > maxLineWidth) maxLineWidth = curW;
  }

  return {
    lines,
    maxLineWidth: Math.max(fontSize, Math.ceil(maxLineWidth)),
    height: Math.ceil(lines.length * lineHeight),
    lineHeight,
  };
}

function measureNodeBoxSize(
  text: string,
  shape: "rectangle" | "ellipse" | "diamond",
  fontSize: number,
  explicitW?: number,
  explicitH?: number,
): { width: number; height: number } {
  let padX = 24;
  let padY = 16;
  let multW = 1;
  let multH = 1;
  if (shape === "diamond") {
    multW = 1.65;
    multH = 1.65;
    padX = 26;
    padY = 18;
  } else if (shape === "ellipse") {
    multW = 1.32;
    multH = 1.35;
    padX = 22;
    padY = 16;
  }

  const wrapTarget = explicitW ? Math.max(88, (explicitW - padX * 2) / multW) : 220;
  const laid = measureTextBlock(text || " ", fontSize, wrapTarget);
  const autoW = Math.max(120, Math.ceil(laid.maxLineWidth * multW + padX * 2));
  const autoH = Math.max(52, Math.ceil(laid.height * multH + padY * 2));
  return {
    width: explicitW ? Math.max(explicitW, autoW) : autoW,
    height: explicitH ? Math.max(explicitH, autoH) : autoH,
  };
}

function makeBoundTextElement(opts: {
  id: string;
  containerId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  text: string;
  color: string;
  fontSize: number;
  fontFamily: number;
  roughness: number;
  textAlign?: string;
}): SketchElement {
  const measured = measureTextBlock(opts.text, opts.fontSize, Math.max(40, opts.width - 16));
  const th = Math.max(measured.height, opts.fontSize * 1.25);
  const tw = Math.min(Math.max(40, opts.width - 16), measured.maxLineWidth + 8);
  return expandCompactElement({
    id: opts.id,
    type: "text",
    x: opts.x + (opts.width - tw) / 2,
    y: opts.y + (opts.height - th) / 2,
    width: tw,
    height: th,
    strokeColor: opts.color,
    roughness: opts.roughness,
    text: opts.text,
    originalText: opts.text,
    fontSize: opts.fontSize,
    fontFamily: opts.fontFamily,
    textAlign: opts.textAlign ?? "center",
    verticalAlign: "middle",
    containerId: opts.containerId,
    lineHeight: 1.25,
    autoResize: true,
  });
}

/** 按弧长求折线的几何中点（避免两点直线取到终点，也让多段正交线标签精准居中）。 */
function polylineMidpoint(points: readonly Point[]): Point {
  if (points.length === 0) return { x: 0, y: 0 };
  if (points.length === 1) return points[0];
  let total = 0;
  const lengths: number[] = [];
  for (let i = 1; i < points.length; i++) {
    const seg = Math.hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y);
    lengths.push(seg);
    total += seg;
  }
  if (total <= 1e-6) return points[0];
  let half = total / 2;
  for (let i = 0; i < lengths.length; i++) {
    const seg = lengths[i];
    if (half <= seg || i === lengths.length - 1) {
      const t = seg > 1e-6 ? Math.max(0, Math.min(1, half / seg)) : 0;
      const a = points[i];
      const b = points[i + 1];
      return {
        x: Math.round(a.x + (b.x - a.x) * t),
        y: Math.round(a.y + (b.y - a.y) * t),
      };
    }
    half -= seg;
  }
  return points[Math.floor(points.length / 2)];
}

/** Excalidraw 仅支持将箭头绑定到容器形状，不支持直接绑定裸 text 元素。 */
function isBindableShape(el: SketchElement | undefined): boolean {
  return el?.type === "rectangle" || el?.type === "ellipse" || el?.type === "diamond";
}

/** 计算从元素中心射向目标点的边界交点（含留白 gap），防止静态 SVG 下箭头刺穿文字或框体中心。 */
function clipLineEndpointToElement(el: SketchElement, target: Point, gap = 6): Point {
  const x = Number(el.x ?? 0);
  const y = Number(el.y ?? 0);
  const w = Math.max(1, Number(el.width ?? 0));
  const h = Math.max(1, Number(el.height ?? 0));
  const cx = x + w / 2;
  const cy = y + h / 2;
  const dx = target.x - cx;
  const dy = target.y - cy;
  const dist = Math.hypot(dx, dy);
  if (dist < 1e-3) return { x: cx, y: cy };

  const rx = w / 2 + gap;
  const ry = h / 2 + gap;
  let t: number;
  if (el.type === "ellipse") {
    const denom = Math.hypot(dx / rx, dy / ry);
    t = denom > 1e-6 ? 1 / denom : 0;
  } else if (el.type === "diamond") {
    const denom = Math.abs(dx) / rx + Math.abs(dy) / ry;
    t = denom > 1e-6 ? 1 / denom : 0;
  } else {
    const tx = Math.abs(dx) > 1e-6 ? rx / Math.abs(dx) : Number.POSITIVE_INFINITY;
    const ty = Math.abs(dy) > 1e-6 ? ry / Math.abs(dy) : Number.POSITIVE_INFINITY;
    t = Math.min(tx, ty);
  }
  // 两元素重叠时避免反向越界，退回不超过半程
  const clamped = Math.min(t, 0.45);
  return {
    x: Math.round(cx + dx * clamped),
    y: Math.round(cy + dy * clamped),
  };
}

/** 为仅含首尾两点的斜向正交箭头合成中折点，保证静态 exportToSvg 直接渲染清晰直角折线。 */
function synthesizeElbowPoints(p1: Point, p2: Point): Point[] {
  const dx = p2.x - p1.x;
  const dy = p2.y - p1.y;
  if (Math.abs(dx) < 6 || Math.abs(dy) < 6) return [p1, p2];
  if (Math.abs(dx) >= Math.abs(dy)) {
    const midX = Math.round((p1.x + p2.x) / 2);
    return [p1, { x: midX, y: p1.y }, { x: midX, y: p2.y }, p2];
  }
  const midY = Math.round((p1.y + p2.y) / 2);
  return [p1, { x: p1.x, y: midY }, { x: p2.x, y: midY }, p2];
}

function makeLinearElement(opts: {
  id: string;
  type: "arrow" | "line";
  points: Point[];
  color: string;
  strokeWidth: number;
  strokeStyle: "solid" | "dashed" | "dotted";
  roughness: number;
  arrowType: "sharp" | "curved" | "elbow";
  startArrowhead: string | null;
  endArrowhead: string | null;
  startElementId?: string | null;
  endElementId?: string | null;
  label?: string;
  labelPosition?: Point;
  fontFamily: number;
}): { line: SketchElement; labelEl?: SketchElement } {
  const origin = opts.points[0];
  const relPts = opts.points.map((p) => [p.x - origin.x, p.y - origin.y]);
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

  const boundElements: { id: string; type: string }[] = [];
  let labelEl: SketchElement | undefined;
  const labelText = opts.label?.trim();
  if (labelText) {
    const labelId = `${opts.id}-label`;
    boundElements.push({ id: labelId, type: "text" });
    const fs = 14;
    const measured = measureTextBlock(labelText, fs);
    const mid = opts.labelPosition ?? polylineMidpoint(opts.points);
    labelEl = expandCompactElement({
      id: labelId,
      type: "text",
      x: mid.x - measured.maxLineWidth / 2,
      y: mid.y - measured.height / 2,
      width: measured.maxLineWidth + 8,
      height: measured.height,
      strokeColor: opts.color,
      roughness: opts.roughness,
      text: labelText,
      originalText: labelText,
      fontSize: fs,
      fontFamily: opts.fontFamily,
      textAlign: "center",
      verticalAlign: "middle",
      containerId: opts.id,
      lineHeight: 1.25,
      autoResize: true,
    });
  }

  const line = expandCompactElement({
    id: opts.id,
    type: opts.type,
    x: origin.x,
    y: origin.y,
    width: Math.max(1, maxX - minX),
    height: Math.max(1, maxY - minY),
    strokeColor: opts.color,
    strokeWidth: opts.strokeWidth,
    strokeStyle: opts.strokeStyle,
    roughness: opts.roughness,
    points: relPts,
    elbowed: opts.arrowType === "elbow",
    roundness: opts.arrowType === "curved" ? { type: 2 } : null,
    startArrowhead: opts.startArrowhead,
    endArrowhead: opts.endArrowhead,
    startBinding: opts.startElementId ? { elementId: opts.startElementId, focus: 0, gap: 5 } : null,
    endBinding: opts.endElementId ? { elementId: opts.endElementId, focus: 0, gap: 5 } : null,
    boundElements,
    seed: hashElementSeed(opts.id),
  });
  return { line, labelEl };
}

/** 编译并运行 elkjs 分层自动布局：输出分组背景框、节点框（含绑定文本）与正交避障连线。 */
async function layoutGraphSpec(
  spec: SketchSpec,
  preset: SketchStylePreset,
): Promise<SketchElement[]> {
  const nodes = Array.isArray(spec.nodes) ? spec.nodes : [];
  const groups = Array.isArray(spec.groups) ? spec.groups : [];
  const edges = Array.isArray(spec.edges) ? spec.edges : [];
  if (nodes.length === 0 && groups.length === 0) return [];

  const { roughness, fontFamily: defaultFont } = stylePresetDefaults(preset);
  const direction = parseLayoutDirection(spec.layout) ?? "TB";
  const nodeSpacing = Math.max(20, num(spec.spacing?.node, 44));
  const layerSpacing = Math.max(36, num(spec.spacing?.layer, 80));

  const groupMap = new Map<string, SketchSpecGroup>();
  for (const g of groups) {
    if (g?.id) groupMap.set(g.id, g);
  }
  const nodeMap = new Map<string, SketchSpecNode>();
  const nodeTextMap = new Map<string, string>();
  const nodeSizes = new Map<string, { width: number; height: number }>();

  for (const n of nodes) {
    if (!n?.id) continue;
    nodeMap.set(n.id, n);
    const shape = parseExcalidrawShape(n.shape);
    const combined = [(n.label ?? n.text ?? n.id).trim(), n.sublabel?.trim() ?? ""]
      .filter(Boolean)
      .join("\n");
    nodeTextMap.set(n.id, combined);
    const fontSize = Math.max(12, Math.min(36, num(n.fontSize, 16)));
    nodeSizes.set(
      n.id,
      measureNodeBoxSize(
        combined,
        shape,
        fontSize,
        optNum(n.width ?? n.w),
        optNum(n.height ?? n.h),
      ),
    );
  }

  const safeParentOf = (gid: string): string | undefined => {
    const visited = new Set<string>([gid]);
    let cur = groupMap.get(gid)?.parent;
    if (!cur || !groupMap.has(cur)) return undefined;
    while (cur) {
      if (visited.has(cur)) return undefined;
      visited.add(cur);
      cur = groupMap.get(cur)?.parent;
    }
    return groupMap.get(gid)?.parent;
  };

  const elkGroupNodes = new Map<string, ElkNode>();
  for (const g of groups) {
    if (!g?.id) continue;
    const titleText = (g.label ?? g.title ?? "").trim();
    const minTitleW = titleText ? measureTextBlock(titleText, 14).maxLineWidth + 48 : 120;
    elkGroupNodes.set(g.id, {
      id: g.id,
      children: [],
      layoutOptions: {
        "elk.padding": titleText
          ? "[top=44,left=24,bottom=24,right=24]"
          : "[top=24,left=24,bottom=24,right=24]",
        "elk.nodeSize.minimum": `(${minTitleW}, 72)`,
        "elk.nodeSize.constraints": "MINIMUM_SIZE",
      },
    });
  }

  const rootChildren: ElkNode[] = [];
  for (const g of groups) {
    if (!g?.id) continue;
    const elkNode = elkGroupNodes.get(g.id);
    if (!elkNode) continue;
    const parentId = safeParentOf(g.id);
    if (parentId && elkGroupNodes.has(parentId)) {
      elkGroupNodes.get(parentId)?.children?.push(elkNode);
    } else {
      rootChildren.push(elkNode);
    }
  }

  for (const n of nodes) {
    if (!n?.id) continue;
    const size = nodeSizes.get(n.id) ?? { width: 140, height: 56 };
    const leaf: ElkNode = { id: n.id, width: size.width, height: size.height };
    if (n.group && elkGroupNodes.has(n.group)) {
      elkGroupNodes.get(n.group)?.children?.push(leaf);
    } else {
      rootChildren.push(leaf);
    }
  }

  const validIds = new Set<string>([...nodeMap.keys(), ...groupMap.keys()]);
  const elkEdges: ElkExtendedEdge[] = [];
  const edgeSpecById = new Map<string, SketchSpecEdge>();
  for (let i = 0; i < edges.length; i++) {
    const e = edges[i];
    if (!e?.from || !e?.to || !validIds.has(e.from) || !validIds.has(e.to)) continue;
    const eid = e.id?.trim() || `edge-${i}-${e.from}-${e.to}`;
    edgeSpecById.set(eid, e);
    const labelText = e.label?.trim();
    const labelSize = labelText ? measureTextBlock(labelText, 14) : null;
    elkEdges.push({
      id: eid,
      sources: [e.from],
      targets: [e.to],
      labels: labelSize
        ? [{ text: labelText, width: labelSize.maxLineWidth + 16, height: labelSize.height + 8 }]
        : undefined,
    });
  }

  const graph: ElkNode = {
    id: "root",
    layoutOptions: {
      "elk.algorithm": "layered",
      "elk.direction": elkDirection(direction),
      "elk.hierarchyHandling": "INCLUDE_CHILDREN",
      "elk.edgeRouting": "ORTHOGONAL",
      "elk.layered.spacing.nodeNodeBetweenLayers": String(layerSpacing),
      "elk.spacing.nodeNode": String(nodeSpacing),
      "elk.spacing.edgeNode": "28",
      "elk.spacing.edgeEdge": "26",
      "elk.spacing.edgeLabel": "10",
      "elk.layered.spacing.edgeNodeBetweenLayers": "28",
      "elk.layered.nodePlacement.strategy": "NETWORK_SIMPLEX",
      "elk.layered.crossingMinimization.strategy": "LAYER_SWEEP",
      "elk.padding": "[top=32,left=32,bottom=32,right=32]",
    },
    children: rootChildren,
    edges: elkEdges,
  };

  const elk = await getElk();
  const laid = await elk.layout(graph);

  const containerOrigin = new Map<string, Point>([["root", { x: 0, y: 0 }]]);
  const groupEls: SketchElement[] = [];
  const nodeEls: SketchElement[] = [];
  const boxMap = new Map<string, SketchElement>();
  const allElkEdges: { edge: ElkExtendedEdge; parentId: string }[] = [];

  const collect = (node: ElkNode, ox: number, oy: number) => {
    const absX = Math.round(ox + (node.x ?? 0));
    const absY = Math.round(oy + (node.y ?? 0));
    containerOrigin.set(node.id, { x: absX, y: absY });

    const g = groupMap.get(node.id);
    const n = nodeMap.get(node.id);
    if (g) {
      const tone: SketchTone = normalizeSketchTone(g.tone) ?? "neutral";
      const tc = resolveToneColors(tone);
      const width = Math.max(80, Math.round(node.width ?? 160));
      const height = Math.max(60, Math.round(node.height ?? 100));
      const titleText = (g.label ?? g.title)?.trim();
      const groupBox = expandCompactElement({
        id: g.id,
        type: "rectangle",
        x: absX,
        y: absY,
        width,
        height,
        strokeColor: g.color ?? tc.frameStroke,
        backgroundColor: g.fillColor ?? tc.frameFill,
        strokeWidth: 1.5,
        strokeStyle: g.dashed === false ? "solid" : "dashed",
        roughness,
        roundness: { type: 3 },
        seed: hashElementSeed(g.id),
        customData: { mocRole: "group", ...(titleText ? { title: titleText } : {}) },
      });
      groupEls.push(groupBox);
      boxMap.set(groupBox.id, groupBox);
      if (titleText) {
        const measured = measureTextBlock(titleText, 14);
        groupEls.push(
          expandCompactElement({
            id: `${g.id}-title`,
            type: "text",
            x: absX + 12,
            y: absY + 10,
            width: measured.maxLineWidth + 8,
            height: measured.height,
            strokeColor: g.color ?? tc.text,
            roughness,
            text: titleText,
            originalText: titleText,
            fontSize: 14,
            fontFamily: defaultFont,
            textAlign: "left",
            verticalAlign: "top",
          }),
        );
      }
    } else if (n) {
      const shape = parseExcalidrawShape(n.shape);
      const tone: SketchTone = normalizeSketchTone(n.tone) ?? "neutral";
      const tc = resolveToneColors(tone);
      const width = Math.max(48, Math.round(node.width ?? 140));
      const height = Math.max(36, Math.round(node.height ?? 56));
      const combined = nodeTextMap.get(n.id) ?? "";
      const fontSize = Math.max(12, Math.min(36, num(n.fontSize, 16)));
      const fontFamily = parseFontFamily(n.fontFamily, defaultFont);
      const bound: { id: string; type: string }[] = [];
      let textEl: SketchElement | null = null;
      if (combined) {
        const textId = `${n.id}-text`;
        bound.push({ id: textId, type: "text" });
        textEl = makeBoundTextElement({
          id: textId,
          containerId: n.id,
          x: absX,
          y: absY,
          width,
          height,
          text: combined,
          color: tc.text,
          fontSize,
          fontFamily,
          roughness,
        });
      }
      const fillMode = n.fillMode;
      const box = expandCompactElement({
        id: n.id,
        type: shape,
        x: absX,
        y: absY,
        width,
        height,
        strokeColor: n.color ?? tc.stroke,
        backgroundColor: fillMode === "none" ? "transparent" : (n.fillColor ?? tc.fill),
        fillStyle: parseFillStyle(fillMode),
        strokeWidth: Math.max(1, num(n.strokeWidth, 2)),
        strokeStyle: parseStrokeStyle(n.strokeStyle, "solid"),
        roughness,
        roundness: n.cornerStyle === "sharp" ? null : { type: 3 },
        boundElements: bound,
        seed: hashElementSeed(n.id),
      });
      nodeEls.push(box);
      boxMap.set(box.id, box);
      if (textEl) nodeEls.push(textEl);
    }

    for (const child of node.children ?? []) collect(child, absX, absY);
    for (const edge of node.edges ?? []) {
      allElkEdges.push({ edge, parentId: edge.container ?? node.id });
    }
  };

  collect(laid, 0, 0);

  const lineEls: SketchElement[] = [];
  for (const { edge, parentId } of allElkEdges) {
    const specEdge = edgeSpecById.get(edge.id);
    if (!specEdge) continue;
    const origin = containerOrigin.get(parentId) ?? { x: 0, y: 0 };
    const section = edge.sections?.[0];
    const pts: Point[] = [];
    if (section) {
      pts.push({
        x: Math.round(origin.x + section.startPoint.x),
        y: Math.round(origin.y + section.startPoint.y),
      });
      for (const bp of section.bendPoints ?? []) {
        pts.push({
          x: Math.round(origin.x + bp.x),
          y: Math.round(origin.y + bp.y),
        });
      }
      pts.push({
        x: Math.round(origin.x + section.endPoint.x),
        y: Math.round(origin.y + section.endPoint.y),
      });
    }
    const startBox = boxMap.get(specEdge.from);
    const endBox = boxMap.get(specEdge.to);
    if (pts.length < 2 && startBox && endBox) {
      pts.push({
        x: Number(startBox.x ?? 0) + Number(startBox.width ?? 0) / 2,
        y: Number(startBox.y ?? 0) + Number(startBox.height ?? 0) / 2,
      });
      pts.push({
        x: Number(endBox.x ?? 0) + Number(endBox.width ?? 0) / 2,
        y: Number(endBox.y ?? 0) + Number(endBox.height ?? 0) / 2,
      });
    }
    if (pts.length < 2) continue;

    const tone: SketchTone = normalizeSketchTone(specEdge.tone) ?? "neutral";
    const tc = resolveToneColors(tone);
    const endHead = parseArrowhead(specEdge.endArrowhead ?? specEdge.endArrow, "arrow");
    const startHead = parseArrowhead(specEdge.startArrowhead ?? specEdge.startArrow, null);
    const rawArrowType = specEdge.arrowType ?? specEdge.arrow;
    const arrowType: "sharp" | "curved" | "elbow" =
      rawArrowType === "curved" || rawArrowType === "sharp" ? rawArrowType : "elbow";

    const elkLabel = edge.labels?.[0];
    const labelPosition =
      elkLabel && typeof elkLabel.x === "number" && typeof elkLabel.y === "number"
        ? {
            x: Math.round(origin.x + elkLabel.x + (elkLabel.width ?? 0) / 2),
            y: Math.round(origin.y + elkLabel.y + (elkLabel.height ?? 0) / 2),
          }
        : undefined;

    const { line, labelEl } = makeLinearElement({
      id: edge.id,
      type: endHead || startHead ? "arrow" : "line",
      points: pts,
      color: specEdge.color ?? tc.edge,
      strokeWidth: Math.max(1, num(specEdge.strokeWidth, 2)),
      strokeStyle: parseStrokeStyle(specEdge.strokeStyle ?? specEdge.style, "solid"),
      roughness,
      arrowType,
      startArrowhead: startHead,
      endArrowhead: endHead,
      startElementId: startBox?.id,
      endElementId: endBox?.id,
      label: specEdge.label,
      labelPosition,
      fontFamily: defaultFont,
    });

    if (startBox && Array.isArray(startBox.boundElements)) {
      startBox.boundElements.push({ id: line.id, type: "arrow" });
    }
    if (endBox && Array.isArray(endBox.boundElements)) {
      endBox.boundElements.push({ id: line.id, type: "arrow" });
    }
    lineEls.push(line);
    if (labelEl) lineEls.push(labelEl);
  }

  return [...groupEls, ...nodeEls, ...lineEls];
}

/** 规范化自由构图 / 截图批注 `elements` 数组（支持归一化 0..1 坐标与 from/to 自动绑定）。 */
function compileFreeformElements(
  rawList: Record<string, unknown>[],
  options: {
    normalized: boolean;
    canvasW: number;
    canvasH: number;
    hasBackgroundImage: boolean;
    preset: SketchStylePreset;
    existingElements: readonly SketchElement[];
  },
): SketchElement[] {
  const { normalized, canvasW, canvasH, hasBackgroundImage, preset } = options;
  const { roughness, fontFamily: defaultFont } = stylePresetDefaults(preset);
  const sx = (v: number) => (normalized ? Math.round(v * canvasW) : v);
  const sy = (v: number) => (normalized ? Math.round(v * canvasH) : v);

  const created: SketchElement[] = [];
  const pendingLines: { raw: Record<string, unknown>; id: string }[] = [];
  let calloutSeq = 0;

  for (const raw of rawList) {
    if (!raw || typeof raw !== "object") continue;
    const kind =
      typeof raw.kind === "string"
        ? raw.kind.trim().toLowerCase()
        : typeof raw.type === "string"
          ? raw.type.trim().toLowerCase()
          : "";
    const id = typeof raw.id === "string" && raw.id.trim() ? raw.id.trim() : nanoid(10);
    const tone = normalizeSketchTone(raw.tone);

    if (kind === "line" || kind === "arrow") {
      pendingLines.push({ raw, id });
      continue;
    }

    if (kind === "frame" || kind === "group") {
      const tc = resolveToneColors(tone ?? "neutral");
      const x = sx(num(raw.x, 0));
      const y = sy(num(raw.y, 0));
      const width = Math.max(40, sx(num(raw.width ?? raw.w, normalized ? 0.3 : 240)));
      const height = Math.max(40, sy(num(raw.height ?? raw.h, normalized ? 0.25 : 160)));
      const title =
        typeof raw.title === "string"
          ? raw.title.trim()
          : typeof raw.label === "string"
            ? raw.label.trim()
            : "";
      created.push(
        expandCompactElement({
          id,
          type: "rectangle",
          x,
          y,
          width,
          height,
          strokeColor: typeof raw.color === "string" ? raw.color : tc.frameStroke,
          backgroundColor: typeof raw.fillColor === "string" ? raw.fillColor : tc.frameFill,
          strokeWidth: Math.max(1, num(raw.strokeWidth, 1.5)),
          strokeStyle: parseStrokeStyle(raw.strokeStyle, raw.dashed === false ? "solid" : "dashed"),
          roughness,
          roundness: raw.cornerStyle === "sharp" ? null : { type: 3 },
          seed: hashElementSeed(id),
          customData: { mocRole: "group", ...(title ? { title } : {}) },
        }),
      );
      if (title) {
        const measured = measureTextBlock(title, 14);
        created.push(
          expandCompactElement({
            id: `${id}-title`,
            type: "text",
            x: x + 12,
            y: y + 10,
            width: measured.maxLineWidth + 8,
            height: measured.height,
            strokeColor: typeof raw.color === "string" ? raw.color : tc.text,
            roughness,
            text: title,
            originalText: title,
            fontSize: 14,
            fontFamily: defaultFont,
          }),
        );
      }
      continue;
    }

    if (
      kind === "box" ||
      kind === "rect" ||
      kind === "rectangle" ||
      kind === "ellipse" ||
      kind === "diamond" ||
      kind === "cylinder" ||
      kind === "pill"
    ) {
      const shape = parseExcalidrawShape(raw.shape ?? (kind === "box" ? "rect" : kind));
      const tc = resolveToneColors(tone ?? (hasBackgroundImage ? "rose" : "neutral"));
      const textStr = [
        typeof raw.text === "string"
          ? raw.text.trim()
          : typeof raw.label === "string"
            ? raw.label.trim()
            : "",
        typeof raw.sublabel === "string" ? raw.sublabel.trim() : "",
      ]
        .filter(Boolean)
        .join("\n");
      const fontSize = Math.max(12, Math.min(48, num(raw.fontSize, 16)));
      const fontFamily = parseFontFamily(raw.fontFamily, defaultFont);
      let width = Math.max(20, sx(num(raw.width ?? raw.w, normalized ? 0.2 : 160)));
      let height = Math.max(20, sy(num(raw.height ?? raw.h, normalized ? 0.1 : 64)));
      if (!hasBackgroundImage && textStr) {
        const fit = measureNodeBoxSize(textStr, shape, fontSize, width, height);
        width = fit.width;
        height = fit.height;
      }
      const x = sx(num(raw.x, 0));
      const y = sy(num(raw.y, 0));
      // 带底图时：空框默认透明描边以高亮区域，含文案的框默认实心淡底卡片以保证在复杂截图上清晰可读
      const fillMode =
        typeof raw.fillMode === "string"
          ? raw.fillMode
          : hasBackgroundImage && !textStr
            ? "none"
            : "solid";
      const bound: { id: string; type: string }[] = [];
      let textEl: SketchElement | null = null;
      if (textStr) {
        const textId = `${id}-text`;
        bound.push({ id: textId, type: "text" });
        textEl = makeBoundTextElement({
          id: textId,
          containerId: id,
          x,
          y,
          width,
          height,
          text: textStr,
          color: typeof raw.color === "string" ? raw.color : tc.text,
          fontSize,
          fontFamily,
          roughness,
          textAlign: typeof raw.align === "string" ? raw.align : "center",
        });
      }
      created.push(
        expandCompactElement({
          id,
          type: shape,
          x,
          y,
          width,
          height,
          strokeColor: typeof raw.color === "string" ? raw.color : tc.stroke,
          backgroundColor:
            fillMode === "none"
              ? "transparent"
              : typeof raw.fillColor === "string"
                ? raw.fillColor
                : tc.fill,
          fillStyle: parseFillStyle(fillMode),
          strokeWidth: Math.max(1, num(raw.strokeWidth, hasBackgroundImage ? 3 : 2)),
          strokeStyle: parseStrokeStyle(raw.strokeStyle, "solid"),
          roughness,
          roundness: raw.cornerStyle === "sharp" ? null : { type: 3 },
          boundElements: bound,
          seed: hashElementSeed(id),
        }),
      );
      if (textEl) created.push(textEl);
      continue;
    }

    if (kind === "text") {
      const tc = resolveToneColors(tone ?? (hasBackgroundImage ? "rose" : "neutral"));
      const text = String(raw.text ?? raw.label ?? "");
      const fontSize = Math.max(12, Math.min(72, num(raw.fontSize, hasBackgroundImage ? 18 : 18)));
      const fontFamily = parseFontFamily(raw.fontFamily, defaultFont);
      const explicitW = optNum(raw.width ?? raw.w) ? sx(num(raw.width ?? raw.w, 0)) : undefined;
      const measured = measureTextBlock(text, fontSize, explicitW);
      created.push(
        expandCompactElement({
          id,
          type: "text",
          x: sx(num(raw.x, 0)),
          y: sy(num(raw.y, 0)),
          width: explicitW ?? measured.maxLineWidth + 8,
          height: measured.height,
          strokeColor: typeof raw.color === "string" ? raw.color : tc.text,
          roughness,
          text,
          originalText: text,
          fontSize,
          fontFamily,
          textAlign: typeof raw.align === "string" ? raw.align : "left",
          verticalAlign: "top",
          seed: hashElementSeed(id),
        }),
      );
      continue;
    }

    // 向后兼容历史 prompt 里的 callout / spotlight / redact，静默降级为标准 Excalidraw 图形
    if (kind === "callout") {
      calloutSeq += 1;
      const number = Math.max(1, Math.round(num(raw.number, calloutSeq)));
      if (number > calloutSeq) calloutSeq = number;
      const tc = resolveToneColors(tone ?? "rose");
      const color = typeof raw.color === "string" ? raw.color : tc.stroke;
      const cx = sx(num(raw.x, 0.5));
      const cy = sy(num(raw.y, 0.5));
      const r = 18;
      const textId = `${id}-num`;
      const rawPtr = raw.pointer;
      const ptr =
        Array.isArray(rawPtr) && rawPtr.length >= 2
          ? { x: sx(num(rawPtr[0], 0)), y: sy(num(rawPtr[1], 0)) }
          : rawPtr && typeof rawPtr === "object"
            ? {
                x: sx(num((rawPtr as { x?: unknown }).x, 0)),
                y: sy(num((rawPtr as { y?: unknown }).y, 0)),
              }
            : null;
      if (ptr) {
        created.push(
          makeLinearElement({
            id: `${id}-ptr`,
            type: "arrow",
            points: [{ x: cx, y: cy }, ptr],
            color,
            strokeWidth: 2,
            strokeStyle: "solid",
            roughness,
            arrowType: "sharp",
            startArrowhead: null,
            endArrowhead: "triangle",
            fontFamily: defaultFont,
          }).line,
        );
      }
      created.push(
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
          boundElements: [{ id: textId, type: "text" }],
        }),
      );
      created.push(
        makeBoundTextElement({
          id: textId,
          containerId: id,
          x: cx - r,
          y: cy - r,
          width: r * 2,
          height: r * 2,
          text: String(number),
          color: "#ffffff",
          fontSize: 16,
          fontFamily: EXCALIDRAW_FONT_FAMILY.Nunito,
          roughness: 0,
        }),
      );
      continue;
    }

    if (kind === "spotlight" || kind === "redact") {
      const tc = resolveToneColors(tone ?? "rose");
      created.push(
        expandCompactElement({
          id,
          type: kind === "spotlight" && raw.shape === "ellipse" ? "ellipse" : "rectangle",
          x: sx(num(raw.x, 0)),
          y: sy(num(raw.y, 0)),
          width: Math.max(16, sx(num(raw.width ?? raw.w, normalized ? 0.25 : 160))),
          height: Math.max(16, sy(num(raw.height ?? raw.h, normalized ? 0.12 : 60))),
          strokeColor: kind === "redact" ? "#27272a" : tc.stroke,
          backgroundColor: kind === "redact" ? "#27272a" : "transparent",
          strokeWidth: kind === "spotlight" ? 3 : 2,
          strokeStyle: kind === "spotlight" ? "dashed" : "solid",
          roughness: 0,
          roundness: { type: 3 },
        }),
      );
    }
  }

  const lookup = new Map<string, SketchElement>();
  for (const el of options.existingElements) lookup.set(el.id, el);
  for (const el of created) lookup.set(el.id, el);

  for (const { raw, id } of pendingLines) {
    const tc = resolveToneColors(normalizeSketchTone(raw.tone) ?? "neutral");
    const fromId = typeof raw.from === "string" ? raw.from.trim() : "";
    const toId = typeof raw.to === "string" ? raw.to.trim() : "";
    const fromEl = fromId ? lookup.get(fromId) : undefined;
    const toEl = toId ? lookup.get(toId) : undefined;

    let pts: Point[];
    if (Array.isArray(raw.points) && raw.points.length >= 2) {
      pts = raw.points
        .map((pt) => {
          if (Array.isArray(pt) && pt.length >= 2) {
            return { x: sx(num(pt[0], 0)), y: sy(num(pt[1], 0)) };
          }
          if (pt && typeof pt === "object") {
            const p = pt as { x?: unknown; y?: unknown };
            return { x: sx(num(p.x, 0)), y: sy(num(p.y, 0)) };
          }
          return null;
        })
        .filter((p): p is Point => p !== null);
    } else {
      const c1 = fromEl
        ? {
            x: Number(fromEl.x ?? 0) + Number(fromEl.width ?? 0) / 2,
            y: Number(fromEl.y ?? 0) + Number(fromEl.height ?? 0) / 2,
          }
        : { x: sx(num(raw.x1, 0)), y: sy(num(raw.y1, 0)) };
      const c2 = toEl
        ? {
            x: Number(toEl.x ?? 0) + Number(toEl.width ?? 0) / 2,
            y: Number(toEl.y ?? 0) + Number(toEl.height ?? 0) / 2,
          }
        : { x: sx(num(raw.x2, 120)), y: sy(num(raw.y2, 0)) };
      const p1 = fromEl ? clipLineEndpointToElement(fromEl, c2) : c1;
      const p2 = toEl ? clipLineEndpointToElement(toEl, c1) : c2;
      pts = [p1, p2];
    }
    if (pts.length < 2) continue;

    const isArrow = raw.kind === "arrow" || raw.type === "arrow" || raw.shape !== "line";
    const endHead = parseArrowhead(raw.endArrowhead ?? raw.endArrow, isArrow ? "arrow" : null);
    const startHead = parseArrowhead(raw.startArrowhead ?? raw.startArrow, null);
    const rawArrowType = raw.arrowType ?? raw.arrow;
    const bothBindable = isBindableShape(fromEl) && isBindableShape(toEl);
    const arrowType: "sharp" | "curved" | "elbow" =
      rawArrowType === "curved" || rawArrowType === "elbow" || rawArrowType === "sharp"
        ? rawArrowType
        : !hasBackgroundImage && bothBindable
          ? "elbow"
          : "sharp";
    if (arrowType === "elbow" && pts.length === 2) {
      pts = synthesizeElbowPoints(pts[0], pts[1]);
    }
    const labelStr =
      typeof raw.label === "string"
        ? raw.label
        : typeof (raw.label as { text?: unknown } | undefined)?.text === "string"
          ? String((raw.label as { text: string }).text)
          : undefined;

    const bindStart = isBindableShape(fromEl) ? fromEl?.id : undefined;
    const bindEnd = isBindableShape(toEl) ? toEl?.id : undefined;
    const { line, labelEl } = makeLinearElement({
      id,
      type: endHead || startHead ? "arrow" : "line",
      points: pts,
      color: typeof raw.color === "string" ? raw.color : tc.edge,
      strokeWidth: Math.max(1, num(raw.strokeWidth, hasBackgroundImage ? 3 : 2)),
      strokeStyle: parseStrokeStyle(raw.strokeStyle ?? raw.style, "solid"),
      roughness,
      arrowType,
      startArrowhead: startHead,
      endArrowhead: endHead,
      startElementId: bindStart,
      endElementId: bindEnd,
      label: labelStr,
      fontFamily: defaultFont,
    });
    if (bindStart && fromEl && Array.isArray(fromEl.boundElements)) {
      fromEl.boundElements.push({ id: line.id, type: "arrow" });
    }
    if (bindEnd && toEl && Array.isArray(toEl.boundElements)) {
      toEl.boundElements.push({ id: line.id, type: "arrow" });
    }
    created.push(line);
    if (labelEl) created.push(labelEl);
  }

  return created;
}

/**
 * 将 JSON 字符串或对象统一编译为标准 Excalidraw v2 `SketchDocument`：
 * 支持标准/紧凑 `.excalidraw` v2、历史自研 `SketchDocument v1` 以及 Agent 声明式 `SketchSpec`。
 */
export async function compileSketchSource(
  rawInput: string | Record<string, unknown>,
  options?: CompileOptions,
): Promise<CompileResult> {
  const parsed: Record<string, unknown> =
    typeof rawInput === "string" ? (JSON.parse(rawInput) as Record<string, unknown>) : rawInput;
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Sketch source must be a JSON object");
  }

  const defaultStyle = options?.defaultStyle ?? "hand-drawn";
  const resolver: ImageAssetResolver =
    options?.resolveImage ?? ((ref) => resolveImageRefToDataUrl(ref, options?.sessionId));

  // 1. 标准 / 紧凑 Excalidraw v2 文档
  if (isSketchDocument(parsed)) {
    const doc = parseNativeOrLegacySketchJson(
      typeof rawInput === "string" ? rawInput : JSON.stringify(parsed),
    );
    const hydrated = await hydrateDocumentFiles(doc, options?.sessionId);
    const effectiveStyle = options?.overrideStyle ?? doc.style;
    return {
      document: {
        ...hydrated.document,
        ...(effectiveStyle ? { style: effectiveStyle } : {}),
      },
      warning: hydrated.warning,
    };
  }

  // 2. 历史自研 SketchDocument v1（无缝升级）
  if (isLegacyV1Document(parsed)) {
    const migrated = migrateLegacyV1Document(parsed);
    const hydrated = await hydrateDocumentFiles(migrated, options?.sessionId);
    const effectiveStyle = options?.overrideStyle ?? migrated.style ?? defaultStyle;
    return {
      document: { ...hydrated.document, style: effectiveStyle },
      warning: hydrated.warning,
    };
  }

  // 3. Agent 声明式 SketchSpec
  const spec = parsed as SketchSpec;
  const effectiveStyle = options?.overrideStyle ?? normalizeSketchStyle(spec.style) ?? defaultStyle;
  let warning: string | undefined;
  let canvasW = num(spec.width, 1200);
  let canvasH = num(spec.height, 800);
  const files: Record<string, SketchFileEntry> = {};
  const bgElements: SketchElement[] = [];

  const rawBg = spec.backgroundImage;
  const bgRef =
    typeof rawBg === "string"
      ? rawBg.trim()
      : rawBg && typeof rawBg === "object" && typeof rawBg.src === "string"
        ? rawBg.src.trim()
        : "";
  if (bgRef) {
    const resolved = await resolver(bgRef);
    if (resolved) {
      const fitted = fitBackgroundCanvasSize(resolved.naturalWidth, resolved.naturalHeight);
      canvasW = fitted.width;
      canvasH = fitted.height;
      const fileId = `bg-${nanoid(8)}`;
      const persistentRef = resolved.persistentRef ?? extractPersistentRefFromUrl(bgRef);
      files[fileId] = {
        id: fileId,
        mimeType: resolved.mimeType,
        dataURL: resolved.dataURL,
        ...(persistentRef ? { ref: persistentRef } : {}),
        created: Date.now(),
      };
      bgElements.push(
        expandCompactElement({
          id: BACKGROUND_IMAGE_ELEMENT_ID,
          type: "image",
          x: 0,
          y: 0,
          width: canvasW,
          height: canvasH,
          strokeColor: "transparent",
          roughness: 0,
          locked: true,
          fileId,
          customData: { mocRole: "background" },
        }),
      );
    } else {
      warning = `Failed to load background image: ${bgRef}`;
    }
  }

  const hasGraph =
    (Array.isArray(spec.nodes) && spec.nodes.length > 0) ||
    (Array.isArray(spec.groups) && spec.groups.length > 0);
  const needsAutoLayout =
    hasGraph &&
    (Boolean(parseLayoutDirection(spec.layout)) ||
      (spec.nodes ?? []).some((n) => optNum(n.x) === undefined || optNum(n.y) === undefined));

  let elements: SketchElement[] = [...bgElements];
  if (needsAutoLayout) {
    elements = [...elements, ...(await layoutGraphSpec(spec, effectiveStyle))];
  } else if (hasGraph) {
    const pseudo: Record<string, unknown>[] = [
      ...(spec.groups ?? []).map((g) => ({ kind: "frame", ...g })),
      ...(spec.nodes ?? []).map((n) => ({ kind: "box", ...n })),
      ...(spec.edges ?? []).map((e) => ({ kind: "arrow", ...e })),
    ];
    elements = [
      ...elements,
      ...compileFreeformElements(pseudo, {
        normalized: spec.coords === "normalized",
        canvasW,
        canvasH,
        hasBackgroundImage: bgElements.length > 0,
        preset: effectiveStyle,
        existingElements: elements,
      }),
    ];
  }

  if (Array.isArray(spec.elements) && spec.elements.length > 0) {
    const freeform = compileFreeformElements(spec.elements, {
      normalized: spec.coords === "normalized",
      canvasW,
      canvasH,
      hasBackgroundImage: bgElements.length > 0,
      preset: effectiveStyle,
      existingElements: elements,
    });
    elements = [...elements, ...freeform];
  }

  const viewBackgroundColor =
    typeof spec.backgroundColor === "string"
      ? spec.backgroundColor
      : spec.background === "white" || spec.background === "grid" || bgElements.length > 0
        ? "#ffffff"
        : spec.background === "dark"
          ? "#18181b"
          : "transparent";

  return {
    document: {
      type: "excalidraw",
      version: 2,
      source: "moc-sketch",
      ...(typeof spec.title === "string" && spec.title.trim() ? { title: spec.title.trim() } : {}),
      style: effectiveStyle,
      elements,
      appState: {
        viewBackgroundColor,
        gridSize: spec.background === "grid" ? 20 : null,
      },
      files,
    },
    warning,
  };
}

/**
 * 对 Excalidraw 场景中现有的图形节点与绑定箭头执行一键 ELK 自动重排（供画板顶栏 `Auto layout` 使用）。
 * 保留未参与拓扑的图片、手绘涂鸦、画幅 frame 与独立文本。
 */
export async function autoLayoutDocument(
  doc: SketchDocument,
  direction: LayoutDirection = "LR",
): Promise<SketchDocument> {
  const active = doc.elements.filter((el) => el && el.isDeleted !== true);
  const groupBoxes = active.filter(
    (el) => el.type === "rectangle" && el.customData?.mocRole === "group",
  );
  const groupIds = new Set(groupBoxes.map((g) => g.id));
  const groupTitleIds = new Set(groupBoxes.map((g) => `${g.id}-title`));

  const nodeShapes = active.filter(
    (el) =>
      (el.type === "rectangle" || el.type === "ellipse" || el.type === "diamond") &&
      !groupIds.has(el.id),
  );
  if (nodeShapes.length < 2) return doc;

  const nodeIds = new Set(nodeShapes.map((n) => n.id));
  const textByContainer = new Map<string, SketchElement>();
  for (const el of active) {
    if (el.type === "text" && typeof el.containerId === "string" && el.containerId) {
      textByContainer.set(el.containerId, el);
    }
  }

  const boundArrows = active.filter((el) => {
    if (el.type !== "arrow" && el.type !== "line") return false;
    const sb = el.startBinding as { elementId?: string } | null | undefined;
    const eb = el.endBinding as { elementId?: string } | null | undefined;
    return Boolean(
      sb?.elementId && nodeIds.has(sb.elementId) && eb?.elementId && nodeIds.has(eb.elementId),
    );
  });

  const consumedIds = new Set<string>([
    ...groupIds,
    ...groupTitleIds,
    ...nodeIds,
    ...boundArrows.map((a) => a.id),
  ]);
  for (const id of [...nodeIds, ...boundArrows.map((a) => a.id)]) {
    const bt = textByContainer.get(id);
    if (bt) consumedIds.add(bt.id);
  }
  const untouched = active.filter((el) => !consumedIds.has(el.id));

  const findParentGroup = (n: SketchElement): string | undefined => {
    const cx = Number(n.x ?? 0) + Number(n.width ?? 0) / 2;
    const cy = Number(n.y ?? 0) + Number(n.height ?? 0) / 2;
    let best: SketchElement | undefined;
    let bestArea = Number.POSITIVE_INFINITY;
    for (const g of groupBoxes) {
      const gx = Number(g.x ?? 0);
      const gy = Number(g.y ?? 0);
      const gw = Number(g.width ?? 0);
      const gh = Number(g.height ?? 0);
      if (cx >= gx && cx <= gx + gw && cy >= gy && cy <= gy + gh) {
        const area = gw * gh;
        if (area < bestArea) {
          bestArea = area;
          best = g;
        }
      }
    }
    return best?.id;
  };

  const spec: SketchSpec = {
    layout: direction,
    groups: groupBoxes.map((g) => {
      const titleEl = active.find((el) => el.id === `${g.id}-title` && el.type === "text");
      return {
        id: g.id,
        title:
          (typeof titleEl?.text === "string" ? titleEl.text : undefined) ??
          (typeof g.customData?.title === "string" ? g.customData.title : undefined),
        color: typeof g.strokeColor === "string" ? g.strokeColor : undefined,
        fillColor: typeof g.backgroundColor === "string" ? g.backgroundColor : undefined,
        dashed: g.strokeStyle !== "solid",
      };
    }),
    nodes: nodeShapes.map((n) => {
      const bt = textByContainer.get(n.id);
      return {
        id: n.id,
        label: typeof bt?.text === "string" ? bt.text : "",
        shape: n.type,
        color: typeof n.strokeColor === "string" ? n.strokeColor : undefined,
        fillColor:
          typeof n.backgroundColor === "string" && n.backgroundColor !== "transparent"
            ? n.backgroundColor
            : undefined,
        fillMode:
          n.backgroundColor === "transparent"
            ? "none"
            : typeof n.fillStyle === "string"
              ? n.fillStyle
              : "solid",
        strokeStyle: typeof n.strokeStyle === "string" ? n.strokeStyle : "solid",
        cornerStyle: n.roundness ? "round" : "sharp",
        strokeWidth: typeof n.strokeWidth === "number" ? n.strokeWidth : 2,
        fontSize: typeof bt?.fontSize === "number" ? bt.fontSize : 16,
        group: findParentGroup(n),
        width: typeof n.width === "number" ? n.width : undefined,
        height: typeof n.height === "number" ? n.height : undefined,
      };
    }),
    edges: boundArrows.flatMap((a) => {
      const sb = a.startBinding as { elementId?: string } | null | undefined;
      const eb = a.endBinding as { elementId?: string } | null | undefined;
      if (!sb?.elementId || !eb?.elementId) return [];
      const lbl = textByContainer.get(a.id);
      return [
        {
          id: a.id,
          from: sb.elementId,
          to: eb.elementId,
          label: typeof lbl?.text === "string" ? lbl.text : undefined,
          color: typeof a.strokeColor === "string" ? a.strokeColor : undefined,
          arrowType: a.elbowed ? "elbow" : a.roundness ? "curved" : "sharp",
          strokeStyle: typeof a.strokeStyle === "string" ? a.strokeStyle : "solid",
          strokeWidth: typeof a.strokeWidth === "number" ? a.strokeWidth : 2,
          startArrowhead: typeof a.startArrowhead === "string" ? a.startArrowhead : "none",
          endArrowhead: typeof a.endArrowhead === "string" ? a.endArrowhead : "none",
        },
      ];
    }),
  };

  const laid = await layoutGraphSpec(spec, doc.style ?? "hand-drawn");
  return {
    ...doc,
    elements: [...untouched, ...laid],
  };
}
