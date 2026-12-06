// Agent 声明式 SketchSpec 编译器与 elkjs 懒加载自动布局引擎：
// 支持三种输入形态（SketchSpec 声明式 DSL、原生 SketchDocument、标准 .excalidraw v2），
// 统一编译为完整可编辑的 SketchDocument，覆盖自动分组正交排版、自由线框构图与底图归一化坐标批注。

import type { ELK, ElkExtendedEdge, ElkNode } from "elkjs/lib/elk-api";
import { nanoid } from "nanoid";
import { getBoundsCenter, getElementLocalBounds, layoutTextLines } from "./geometry";
import { importSketchFromJson } from "./serialization";
import {
  getSketchStyleConfig,
  hashElementSeed,
  normalizeSketchStyle,
  normalizeSketchTone,
  resolveToneColors,
  type SketchStylePreset,
  type SketchTone,
} from "./theme";
import {
  type Arrowhead,
  type ArrowType,
  type BoxShapeElement,
  type BoxShapeKind,
  type CalloutElement,
  type CanvasBackground,
  type CornerStyle,
  type FillMode,
  type FontFamily,
  type FrameElement,
  fitBackgroundCanvasSize,
  type LineElement,
  type Point,
  type RedactElement,
  type SketchBackgroundImage,
  type SketchDocument,
  type SketchElement,
  type SpotlightElement,
  type StrokeStyle,
  type TextAlign,
  type TextElement,
  withLinePoints,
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
  fillMode?: FillMode;
  strokeStyle?: StrokeStyle;
  cornerStyle?: CornerStyle;
  strokeWidth?: number;
  fontSize?: number;
  fontFamily?: FontFamily;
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
  arrow?: ArrowType;
  arrowType?: ArrowType;
  style?: StrokeStyle;
  strokeStyle?: StrokeStyle;
  strokeWidth?: number;
  startArrow?: Arrowhead;
  endArrow?: Arrowhead;
  startArrowhead?: Arrowhead;
  endArrowhead?: Arrowhead;
};

export type SketchSpec = {
  title?: string;
  style?: string;
  background?: CanvasBackground;
  backgroundColor?: string;
  backgroundImage?: string | SketchBackgroundImage | null;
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

export type BackgroundImageResolver = (
  ref: string,
) => Promise<{ src: string; naturalWidth: number; naturalHeight: number } | null>;

export type CompileOptions = {
  defaultStyle?: SketchStylePreset;
  hostDark?: boolean;
  overrideStyle?: SketchStylePreset;
  resolveBackgroundImage?: BackgroundImageResolver;
};

export type CompileResult = {
  document: SketchDocument;
  /** 若输入包含未解析的外部底图引用且未加载成功，附带非致命提示。 */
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

const VALID_SHAPES = new Set<BoxShapeKind>(["rect", "ellipse", "diamond", "cylinder", "pill"]);
const VALID_ARROW_TYPES = new Set<ArrowType>(["sharp", "curved", "elbow"]);
const VALID_ARROWHEADS = new Set<Arrowhead>([
  "none",
  "arrow",
  "triangle",
  "triangle-outline",
  "circle",
  "circle-outline",
  "diamond",
  "bar",
]);
const VALID_STROKE_STYLES = new Set<StrokeStyle>(["solid", "dashed", "dotted"]);
const VALID_FILL_MODES = new Set<FillMode>([
  "none",
  "translucent",
  "solid",
  "hachure",
  "cross-hatch",
]);
const VALID_FONTS = new Set<FontFamily>(["sans", "hand", "mono"]);

function parseBoxShape(raw: unknown): BoxShapeKind {
  if (typeof raw !== "string") return "rect";
  const s = raw.trim().toLowerCase();
  if (s === "rectangle" || s === "box") return "rect";
  if (s === "circle" || s === "oval") return "ellipse";
  if (s === "database" || s === "db" || s === "storage") return "cylinder";
  if (s === "stadium" || s === "capsule" || s === "rounded") return "pill";
  return VALID_SHAPES.has(s as BoxShapeKind) ? (s as BoxShapeKind) : "rect";
}

function parseArrowType(raw: unknown, fallback: ArrowType = "elbow"): ArrowType {
  if (typeof raw === "string" && VALID_ARROW_TYPES.has(raw as ArrowType)) {
    return raw as ArrowType;
  }
  return fallback;
}

function parseArrowhead(raw: unknown, fallback: Arrowhead): Arrowhead {
  if (typeof raw === "string" && VALID_ARROWHEADS.has(raw as Arrowhead)) {
    return raw as Arrowhead;
  }
  return fallback;
}

function parseStrokeStyle(raw: unknown, fallback: StrokeStyle = "solid"): StrokeStyle {
  if (typeof raw === "string" && VALID_STROKE_STYLES.has(raw as StrokeStyle)) {
    return raw as StrokeStyle;
  }
  return fallback;
}

function parseFillMode(raw: unknown, fallback: FillMode): FillMode {
  if (typeof raw === "string" && VALID_FILL_MODES.has(raw as FillMode)) {
    return raw as FillMode;
  }
  return fallback;
}

function parseFontFamily(raw: unknown): FontFamily | undefined {
  if (typeof raw === "string" && VALID_FONTS.has(raw as FontFamily)) {
    return raw as FontFamily;
  }
  return undefined;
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

function num(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function optNum(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** 测量文本折行后的真实最大行宽（不受 `layoutTextLines` 固定文本框下限 `maxWidth` 撑宽影响）。 */
function measureActualTextSize(
  text: string,
  fontSize: number,
  fontFamily: FontFamily,
  wrapTarget: number,
  weight = 500,
): { width: number; lines: number; lineHeight: number } {
  const unwrapped = layoutTextLines(text || " ", fontSize, fontFamily, undefined, weight);
  if (unwrapped.maxLineWidth <= wrapTarget) {
    return {
      width: unwrapped.maxLineWidth,
      lines: unwrapped.lines.length,
      lineHeight: unwrapped.lineHeight,
    };
  }
  const wrapped = layoutTextLines(text || " ", fontSize, fontFamily, wrapTarget, weight);
  let actualMax = fontSize * 0.6;
  for (const line of wrapped.lines) {
    const lineW = layoutTextLines(
      line || " ",
      fontSize,
      fontFamily,
      undefined,
      weight,
    ).maxLineWidth;
    if (lineW > actualMax) actualMax = lineW;
  }
  return {
    width: actualMax,
    lines: wrapped.lines.length,
    lineHeight: wrapped.lineHeight,
  };
}

/** 测量节点文本与副标题，算出宽裕防溢出的节点逻辑宽高。 */
function measureNodeBoxSize(
  label: string,
  sublabel: string | undefined,
  shape: BoxShapeKind,
  fontSize: number,
  fontFamily: FontFamily,
  explicitW?: number,
  explicitH?: number,
): { width: number; height: number } {
  let padX = 22;
  let padY = 14;
  let multW = 1;
  let multH = 1;
  if (shape === "diamond") {
    multW = 1.62;
    multH = 1.65;
    padX = 24;
    padY = 18;
  } else if (shape === "ellipse") {
    multW = 1.32;
    multH = 1.35;
    padX = 20;
    padY = 14;
  } else if (shape === "pill") {
    padX = 28;
    padY = 14;
  } else if (shape === "cylinder") {
    padX = 24;
    padY = 22;
  }

  const wrapTarget = explicitW ? Math.max(80, (explicitW - padX * 2) / multW) : 210;
  const mainLaid = measureActualTextSize(label || " ", fontSize, fontFamily, wrapTarget);
  const subFs = Math.max(11, Math.round(fontSize * 0.78));
  const subLaid = sublabel?.trim()
    ? measureActualTextSize(sublabel.trim(), subFs, fontFamily, wrapTarget, 400)
    : null;

  const contentW = Math.max(mainLaid.width, subLaid ? subLaid.width : 0, fontSize * 3);
  const mainH = mainLaid.lines * mainLaid.lineHeight;
  const subH = subLaid ? subLaid.lines * subLaid.lineHeight + 5 : 0;
  const contentH = mainH + subH;

  const autoW = Math.max(116, Math.ceil(contentW * multW + padX * 2));
  const autoH = Math.max(shape === "cylinder" ? 68 : 50, Math.ceil(contentH * multH + padY * 2));
  return {
    width: explicitW ? Math.max(explicitW, autoW) : autoW,
    height: explicitH ? Math.max(explicitH, autoH) : autoH,
  };
}

/** 计算线段端点对目标包围盒的归一化绑定锚点（钳制在 [-1, 1]）。 */
function anchorFromPoint(target: BoxShapeElement, pt: Point): Point {
  const local = getElementLocalBounds(target);
  const center = getBoundsCenter(local);
  const rx = Math.max(1, local.width / 2);
  const ry = Math.max(1, local.height / 2);
  return {
    x: Math.max(-1, Math.min(1, (pt.x - center.x) / rx)),
    y: Math.max(-1, Math.min(1, (pt.y - center.y) / ry)),
  };
}

/** 判断某个纯对象是否为 SketchSpec（而非原生 SketchDocument 或 Excalidraw v2）。 */
function isNativeSketchDocument(obj: Record<string, unknown>): boolean {
  return obj.version === 1 && Array.isArray(obj.elements) && typeof obj.width === "number";
}

function isExcalidrawDocument(obj: Record<string, unknown>): boolean {
  return obj.type === "excalidraw" && Array.isArray(obj.elements);
}

/** 将底图引用（字符串 URI/路径或完整 SketchBackgroundImage）解析为画布可用的底图对象。 */
async function resolveBackground(
  rawBg: unknown,
  resolver?: BackgroundImageResolver,
): Promise<{ bg: SketchBackgroundImage | null; warning?: string }> {
  if (!rawBg) return { bg: null };
  if (typeof rawBg === "object" && rawBg !== null) {
    const obj = rawBg as Record<string, unknown>;
    if (typeof obj.src === "string" && obj.src.trim()) {
      const src = obj.src.trim();
      const needsResolve =
        !src.startsWith("data:") &&
        !src.startsWith("blob:") &&
        !src.startsWith("/fs/raw") &&
        !src.startsWith("http://") &&
        !src.startsWith("https://");
      if (needsResolve && resolver) {
        const resolved = await resolver(src);
        if (resolved) {
          return {
            bg: {
              src: resolved.src,
              naturalWidth: resolved.naturalWidth,
              naturalHeight: resolved.naturalHeight,
              rotate:
                obj.rotate === 90 || obj.rotate === 180 || obj.rotate === 270 ? obj.rotate : 0,
              crop: (obj.crop as SketchBackgroundImage["crop"]) ?? null,
            },
          };
        }
        return { bg: null, warning: `Failed to resolve background image: ${src}` };
      }
      const nw = num(obj.naturalWidth, 1200);
      const nh = num(obj.naturalHeight, 800);
      return {
        bg: {
          src,
          naturalWidth: nw,
          naturalHeight: nh,
          rotate: obj.rotate === 90 || obj.rotate === 180 || obj.rotate === 270 ? obj.rotate : 0,
          crop: (obj.crop as SketchBackgroundImage["crop"]) ?? null,
        },
      };
    }
    return { bg: null };
  }
  if (typeof rawBg === "string" && rawBg.trim()) {
    const ref = rawBg.trim();
    if (resolver) {
      const resolved = await resolver(ref);
      if (resolved) {
        return {
          bg: {
            src: resolved.src,
            naturalWidth: resolved.naturalWidth,
            naturalHeight: resolved.naturalHeight,
            rotate: 0,
            crop: null,
          },
        };
      }
      return { bg: null, warning: `Failed to load background image: ${ref}` };
    }
    return { bg: null, warning: `Background image resolver unavailable: ${ref}` };
  }
  return { bg: null };
}

/** 编译并运行 elkjs 自动布局：输出分组 Frame、节点 Box 与正交避障 Line。 */
async function layoutGraphSpec(
  spec: SketchSpec,
  preset: SketchStylePreset,
  hostDark: boolean,
): Promise<SketchElement[]> {
  const nodes = Array.isArray(spec.nodes) ? spec.nodes : [];
  const groups = Array.isArray(spec.groups) ? spec.groups : [];
  const edges = Array.isArray(spec.edges) ? spec.edges : [];
  if (nodes.length === 0 && groups.length === 0) return [];

  const styleCfg = getSketchStyleConfig(preset);
  const direction = parseLayoutDirection(spec.layout) ?? "TB";
  const nodeSpacing = Math.max(16, num(spec.spacing?.node, 40));
  const layerSpacing = Math.max(32, num(spec.spacing?.layer, 76));

  const groupMap = new Map<string, SketchSpecGroup>();
  for (const g of groups) {
    if (g?.id) groupMap.set(g.id, g);
  }
  const nodeMap = new Map<string, SketchSpecNode>();
  const nodeSizes = new Map<string, { width: number; height: number }>();
  for (const n of nodes) {
    if (!n?.id) continue;
    nodeMap.set(n.id, n);
    const shape = parseBoxShape(n.shape);
    const label = (n.label ?? n.text ?? n.id).trim();
    const fontSize = Math.max(12, Math.min(36, num(n.fontSize, 16)));
    const fontFamily = parseFontFamily(n.fontFamily) ?? styleCfg.defaultFont;
    nodeSizes.set(
      n.id,
      measureNodeBoxSize(
        label,
        n.sublabel,
        shape,
        fontSize,
        fontFamily,
        optNum(n.width ?? n.w),
        optNum(n.height ?? n.h),
      ),
    );
  }

  // 防环解析每个分组的有效父级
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
    const minTitleW = titleText
      ? Math.ceil(layoutTextLines(titleText, 13, styleCfg.defaultFont).maxLineWidth + 44)
      : 120;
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
    const elkLeaf: ElkNode = {
      id: n.id,
      width: size.width,
      height: size.height,
    };
    if (n.group && elkGroupNodes.has(n.group)) {
      elkGroupNodes.get(n.group)?.children?.push(elkLeaf);
    } else {
      rootChildren.push(elkLeaf);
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
    const labelSize = labelText ? layoutTextLines(labelText, 13, styleCfg.defaultFont) : null;
    elkEdges.push({
      id: eid,
      sources: [e.from],
      targets: [e.to],
      labels: labelSize
        ? [
            {
              text: labelText,
              width: Math.ceil(labelSize.maxLineWidth + 16),
              height: Math.ceil(labelSize.lines.length * labelSize.lineHeight + 8),
            },
          ]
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

  // 递归展开绝对世界坐标，并记录每个容器（含 root）的绝对原点用于还原 ELK 边坐标
  const containerOrigin = new Map<string, Point>([["root", { x: 0, y: 0 }]]);
  const frames: FrameElement[] = [];
  const boxes: BoxShapeElement[] = [];
  const boxById = new Map<string, BoxShapeElement>();
  const allElkEdges: { edge: ElkExtendedEdge; parentId: string }[] = [];

  const collect = (node: ElkNode, ox: number, oy: number) => {
    const absX = ox + (node.x ?? 0);
    const absY = oy + (node.y ?? 0);
    containerOrigin.set(node.id, { x: absX, y: absY });

    const g = groupMap.get(node.id);
    const n = nodeMap.get(node.id);
    if (g) {
      const tone: SketchTone | undefined =
        normalizeSketchTone(g.tone) ?? (g.color ? undefined : "neutral");
      const fallbackColors = resolveToneColors(tone ?? "neutral", hostDark);
      frames.push({
        id: g.id,
        kind: "frame",
        x: Math.round(absX),
        y: Math.round(absY),
        width: Math.max(80, Math.round(node.width ?? 160)),
        height: Math.max(60, Math.round(node.height ?? 100)),
        title: (g.label ?? g.title)?.trim() || undefined,
        tone,
        color: g.color ?? fallbackColors.frameStroke,
        fillColor: g.fillColor ?? fallbackColors.frameFill,
        strokeWidth: 1.5,
        strokeStyle: g.dashed === false ? "solid" : "dashed",
        cornerStyle: "round",
        rotation: 0,
        opacity: 1,
        seed: hashElementSeed(g.id),
      });
    } else if (n) {
      const shape = parseBoxShape(n.shape);
      const tone: SketchTone | undefined =
        normalizeSketchTone(n.tone) ?? (n.color ? undefined : "neutral");
      const fallbackColors = resolveToneColors(tone ?? "neutral", hostDark);
      const label = (n.label ?? n.text ?? n.id).trim();
      const box: BoxShapeElement = {
        id: n.id,
        kind: "box",
        shape,
        x: Math.round(absX),
        y: Math.round(absY),
        width: Math.max(48, Math.round(node.width ?? 140)),
        height: Math.max(36, Math.round(node.height ?? 56)),
        tone,
        color: n.color ?? fallbackColors.stroke,
        fillColor: n.fillColor ?? fallbackColors.fill,
        strokeWidth: Math.max(1, num(n.strokeWidth, 1.8)),
        fillMode: parseFillMode(n.fillMode, "solid"),
        strokeStyle: parseStrokeStyle(n.strokeStyle, "solid"),
        cornerStyle: n.cornerStyle === "sharp" ? "sharp" : "round",
        boundText: label
          ? {
              text: label,
              fontSize: Math.max(12, Math.min(36, num(n.fontSize, 16))),
              fontFamily: parseFontFamily(n.fontFamily),
              align: "center",
            }
          : undefined,
        sublabel: n.sublabel?.trim() || undefined,
        rotation: 0,
        opacity: 1,
        seed: hashElementSeed(n.id),
      };
      boxes.push(box);
      boxById.set(box.id, box);
    }

    for (const child of node.children ?? []) {
      collect(child, absX, absY);
    }
    for (const edge of node.edges ?? []) {
      allElkEdges.push({ edge, parentId: edge.container ?? node.id });
    }
  };

  collect(laid, 0, 0);

  const lines: LineElement[] = [];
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
    const startBox = boxById.get(specEdge.from);
    const endBox = boxById.get(specEdge.to);
    if (pts.length < 2 && startBox && endBox) {
      pts.push(getBoundsCenter(getElementLocalBounds(startBox)));
      pts.push(getBoundsCenter(getElementLocalBounds(endBox)));
    }
    if (pts.length < 2) continue;

    const tone: SketchTone | undefined =
      normalizeSketchTone(specEdge.tone) ?? (specEdge.color ? undefined : "neutral");
    const fallbackColors = resolveToneColors(tone ?? "neutral", hostDark);
    const endHead = parseArrowhead(specEdge.endArrowhead ?? specEdge.endArrow, "arrow");
    const startHead = parseArrowhead(specEdge.startArrowhead ?? specEdge.startArrow, "none");
    const arrowType = parseArrowType(specEdge.arrowType ?? specEdge.arrow, "elbow");
    const labelText = specEdge.label?.trim();
    const elkLabel = edge.labels?.[0];
    const labelPosition: Point | undefined =
      labelText && elkLabel && typeof elkLabel.x === "number" && typeof elkLabel.y === "number"
        ? {
            x: Math.round(origin.x + elkLabel.x + (elkLabel.width ?? 0) / 2),
            y: Math.round(origin.y + elkLabel.y + (elkLabel.height ?? 0) / 2),
          }
        : undefined;

    const baseLine: LineElement = {
      id: edge.id,
      kind: "line",
      shape: endHead !== "none" || startHead !== "none" ? "arrow" : "line",
      x1: pts[0].x,
      y1: pts[0].y,
      x2: pts[pts.length - 1].x,
      y2: pts[pts.length - 1].y,
      arrowType,
      startArrowhead: startHead,
      endArrowhead: endHead,
      startBinding: startBox
        ? { elementId: startBox.id, anchor: anchorFromPoint(startBox, pts[0]), gap: 4 }
        : null,
      endBinding: endBox
        ? { elementId: endBox.id, anchor: anchorFromPoint(endBox, pts[pts.length - 1]), gap: 4 }
        : null,
      label: labelText
        ? {
            text: labelText,
            fontSize: 13,
          }
        : undefined,
      labelPosition,
      tone,
      color: specEdge.color ?? fallbackColors.edge,
      strokeWidth: Math.max(1, num(specEdge.strokeWidth, 1.8)),
      strokeStyle: parseStrokeStyle(specEdge.strokeStyle ?? specEdge.style, "solid"),
      rotation: 0,
      opacity: 1,
      seed: hashElementSeed(edge.id),
    };
    lines.push(withLinePoints(baseLine, pts));
  }

  // 分层顺序：分组框在底层 → 节点框在中层 → 连线在顶层
  return [...frames, ...boxes, ...lines];
}

/** 规范化自由构图/截图批注 `elements` 数组（支持简化属性、归一化 0..1 坐标与 from/to 自动绑定）。 */
function compileFreeformElements(
  rawList: Record<string, unknown>[],
  options: {
    normalized: boolean;
    canvasW: number;
    canvasH: number;
    hasBackgroundImage: boolean;
    preset: SketchStylePreset;
    hostDark: boolean;
    existingElements: readonly SketchElement[];
  },
): SketchElement[] {
  const { normalized, canvasW, canvasH, hasBackgroundImage, preset, hostDark } = options;
  const styleCfg = getSketchStyleConfig(preset);
  const sx = (v: number) => (normalized ? Math.round(v * canvasW) : v);
  const sy = (v: number) => (normalized ? Math.round(v * canvasH) : v);
  const sr = (v: number) =>
    normalized && v > 0 && v <= 1 ? Math.max(12, Math.round(v * Math.min(canvasW, canvasH))) : v;

  const created: SketchElement[] = [];
  const pendingLines: { raw: Record<string, unknown>; id: string }[] = [];
  let calloutSeq = 0;

  for (const raw of rawList) {
    if (!raw || typeof raw !== "object") continue;
    const kind = typeof raw.kind === "string" ? raw.kind.trim().toLowerCase() : "";
    const id = typeof raw.id === "string" && raw.id.trim() ? raw.id.trim() : nanoid(10);
    const rotation = num(raw.rotation, 0);
    const opacity = Math.max(0.05, Math.min(1, num(raw.opacity, 1)));
    const tone = normalizeSketchTone(raw.tone);
    const seed = optNum(raw.seed) ?? hashElementSeed(id);

    if (kind === "line" || kind === "arrow") {
      pendingLines.push({ raw, id });
      continue;
    }

    if (kind === "frame" || kind === "group") {
      const effectiveTone = tone ?? (typeof raw.color === "string" ? undefined : "neutral");
      const tc = resolveToneColors(effectiveTone ?? "neutral", hostDark);
      const frame: FrameElement = {
        id,
        kind: "frame",
        x: sx(num(raw.x, 0)),
        y: sy(num(raw.y, 0)),
        width: Math.max(40, sx(num(raw.width ?? raw.w, normalized ? 0.3 : 240))),
        height: Math.max(40, sy(num(raw.height ?? raw.h, normalized ? 0.25 : 160))),
        title:
          typeof raw.title === "string"
            ? raw.title
            : typeof raw.label === "string"
              ? raw.label
              : undefined,
        tone: effectiveTone,
        color: typeof raw.color === "string" ? raw.color : tc.frameStroke,
        fillColor: typeof raw.fillColor === "string" ? raw.fillColor : tc.frameFill,
        strokeWidth: Math.max(1, num(raw.strokeWidth, 1.5)),
        strokeStyle: parseStrokeStyle(raw.strokeStyle, raw.dashed === false ? "solid" : "dashed"),
        cornerStyle: raw.cornerStyle === "sharp" ? "sharp" : "round",
        rotation,
        opacity,
        seed,
      };
      created.push(frame);
      continue;
    }

    if (
      kind === "box" ||
      kind === "rect" ||
      kind === "ellipse" ||
      kind === "diamond" ||
      kind === "cylinder" ||
      kind === "pill"
    ) {
      const shape = parseBoxShape(raw.shape ?? (kind === "box" ? "rect" : kind));
      const defaultTone: SketchTone = hasBackgroundImage ? "rose" : "neutral";
      const effectiveTone = tone ?? (typeof raw.color === "string" ? undefined : defaultTone);
      const tc = resolveToneColors(effectiveTone ?? defaultTone, hostDark);
      const textStr =
        typeof raw.text === "string"
          ? raw.text
          : typeof raw.label === "string"
            ? raw.label
            : typeof (raw.boundText as { text?: unknown } | undefined)?.text === "string"
              ? String((raw.boundText as { text: string }).text)
              : "";
      const sublabel =
        typeof raw.sublabel === "string" ? raw.sublabel.trim() || undefined : undefined;
      const fontSize = Math.max(11, Math.min(48, num(raw.fontSize, 16)));
      const fontFamily = parseFontFamily(raw.fontFamily);
      let w = Math.max(16, sx(num(raw.width ?? raw.w, normalized ? 0.2 : 160)));
      let h = Math.max(16, sy(num(raw.height ?? raw.h, normalized ? 0.1 : 64)));
      // 无底图自由构图时自动撑大过小盒体防文字溢出；有底图标注时忠实保留目标框选范围
      if (!hasBackgroundImage && (textStr.trim() || sublabel)) {
        const fit = measureNodeBoxSize(
          textStr.trim(),
          sublabel,
          shape,
          fontSize,
          fontFamily ?? styleCfg.defaultFont,
          w,
          h,
        );
        w = fit.width;
        h = fit.height;
      }
      // 有底图框选批注默认空心描边（不遮挡截图），无底图架构节点默认实色柔和淡底
      const defaultFillMode: FillMode = hasBackgroundImage ? "none" : "solid";
      const box: BoxShapeElement = {
        id,
        kind: "box",
        shape,
        x: sx(num(raw.x, 0)),
        y: sy(num(raw.y, 0)),
        width: w,
        height: h,
        tone: effectiveTone,
        color: typeof raw.color === "string" ? raw.color : tc.stroke,
        fillColor: typeof raw.fillColor === "string" ? raw.fillColor : tc.fill,
        strokeWidth: Math.max(1, num(raw.strokeWidth, hasBackgroundImage ? 3 : 1.8)),
        fillMode: parseFillMode(raw.fillMode, defaultFillMode),
        strokeStyle: parseStrokeStyle(raw.strokeStyle, "solid"),
        cornerStyle: raw.cornerStyle === "sharp" ? "sharp" : "round",
        boundText: textStr.trim()
          ? {
              text: textStr.trim(),
              fontSize,
              fontFamily,
              align:
                raw.align === "left" || raw.align === "right" ? (raw.align as TextAlign) : "center",
            }
          : undefined,
        sublabel,
        rotation,
        opacity,
        seed,
      };
      created.push(box);
      continue;
    }

    if (kind === "callout") {
      calloutSeq += 1;
      const number = Math.max(1, Math.round(num(raw.number, calloutSeq)));
      if (number > calloutSeq) calloutSeq = number;
      const effectiveTone = tone ?? (typeof raw.color === "string" ? undefined : "rose");
      const tc = resolveToneColors(effectiveTone ?? "rose", hostDark);
      const rawPtr = raw.pointer;
      const pointer =
        Array.isArray(rawPtr) && rawPtr.length >= 2
          ? { x: sx(num(rawPtr[0], 0)), y: sy(num(rawPtr[1], 0)) }
          : rawPtr && typeof rawPtr === "object"
            ? {
                x: sx(num((rawPtr as { x?: unknown }).x, 0)),
                y: sy(num((rawPtr as { y?: unknown }).y, 0)),
              }
            : null;
      const callout: CalloutElement = {
        id,
        kind: "callout",
        x: sx(num(raw.x, 0.5)),
        y: sy(num(raw.y, 0.5)),
        radius: Math.max(12, Math.min(48, sr(num(raw.radius, normalized ? 18 : 18)))),
        number,
        tone: effectiveTone,
        color: typeof raw.color === "string" ? raw.color : tc.stroke,
        pointer,
        rotation,
        opacity,
        seed,
      };
      created.push(callout);
      continue;
    }

    if (kind === "spotlight") {
      const spotlight: SpotlightElement = {
        id,
        kind: "spotlight",
        shape: raw.shape === "ellipse" ? "ellipse" : "rect",
        x: sx(num(raw.x, 0.1)),
        y: sy(num(raw.y, 0.1)),
        width: Math.max(16, sx(num(raw.width ?? raw.w, normalized ? 0.3 : 200))),
        height: Math.max(16, sy(num(raw.height ?? raw.h, normalized ? 0.2 : 120))),
        dimOpacity: Math.max(0.15, Math.min(0.85, num(raw.dimOpacity, 0.52))),
        cornerStyle: raw.cornerStyle === "sharp" ? "sharp" : "round",
        rotation,
        opacity,
        seed,
      };
      created.push(spotlight);
      continue;
    }

    if (kind === "redact") {
      const redact: RedactElement = {
        id,
        kind: "redact",
        x: sx(num(raw.x, 0)),
        y: sy(num(raw.y, 0)),
        width: Math.max(12, sx(num(raw.width ?? raw.w, normalized ? 0.2 : 120))),
        height: Math.max(12, sy(num(raw.height ?? raw.h, normalized ? 0.06 : 36))),
        mode: raw.mode === "blur" ? "blur" : "pixelate",
        intensity: Math.max(4, Math.min(32, Math.round(num(raw.intensity, 12)))),
        rotation,
        opacity,
        seed,
      };
      created.push(redact);
      continue;
    }

    if (kind === "text") {
      const defaultTone: SketchTone = hasBackgroundImage ? "rose" : "neutral";
      const effectiveTone = tone ?? (typeof raw.color === "string" ? undefined : defaultTone);
      const tc = resolveToneColors(effectiveTone ?? defaultTone, hostDark);
      const textEl: TextElement = {
        id,
        kind: "text",
        x: sx(num(raw.x, 0)),
        y: sy(num(raw.y, 0)),
        text: String(raw.text ?? raw.label ?? ""),
        tone: effectiveTone,
        color: typeof raw.color === "string" ? raw.color : tc.text,
        fontSize: Math.max(11, Math.min(72, num(raw.fontSize, hasBackgroundImage ? 16 : 18))),
        pill: typeof raw.pill === "boolean" ? raw.pill : hasBackgroundImage,
        fontFamily: parseFontFamily(raw.fontFamily),
        align: raw.align === "center" || raw.align === "right" ? (raw.align as TextAlign) : "left",
        width: optNum(raw.width ?? raw.w) ? sx(num(raw.width ?? raw.w, 0)) : undefined,
        rotation,
        opacity,
        seed,
      };
      created.push(textEl);
    }
  }

  // 解析连线：支持 from/to 自动绑定到已创建元素（含自动布局节点）或自由点列
  const lookup = new Map<string, SketchElement>();
  for (const el of options.existingElements) lookup.set(el.id, el);
  for (const el of created) lookup.set(el.id, el);

  for (const { raw, id } of pendingLines) {
    const tone =
      normalizeSketchTone(raw.tone) ?? (typeof raw.color === "string" ? undefined : "neutral");
    const tc = resolveToneColors(tone ?? "neutral", hostDark);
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
      const p1 = fromEl
        ? getBoundsCenter(getElementLocalBounds(fromEl))
        : { x: sx(num(raw.x1, 0)), y: sy(num(raw.y1, 0)) };
      const p2 = toEl
        ? getBoundsCenter(getElementLocalBounds(toEl))
        : { x: sx(num(raw.x2, 120)), y: sy(num(raw.y2, 0)) };
      pts = [p1, p2];
    }
    if (pts.length < 2) continue;

    const isArrow = raw.kind === "arrow" || raw.shape !== "line";
    const endHead = parseArrowhead(raw.endArrowhead ?? raw.endArrow, isArrow ? "arrow" : "none");
    const startHead = parseArrowhead(raw.startArrowhead ?? raw.startArrow, "none");
    const labelStr =
      typeof raw.label === "string"
        ? raw.label
        : typeof (raw.label as { text?: unknown } | undefined)?.text === "string"
          ? String((raw.label as { text: string }).text)
          : "";

    const line: LineElement = withLinePoints(
      {
        id,
        kind: "line",
        shape: endHead !== "none" || startHead !== "none" ? "arrow" : "line",
        x1: pts[0].x,
        y1: pts[0].y,
        x2: pts[pts.length - 1].x,
        y2: pts[pts.length - 1].y,
        arrowType: parseArrowType(raw.arrowType ?? raw.arrow, fromEl || toEl ? "elbow" : "sharp"),
        startArrowhead: startHead,
        endArrowhead: endHead,
        startBinding: fromEl ? { elementId: fromEl.id, anchor: { x: 0, y: 0 }, gap: 5 } : null,
        endBinding: toEl ? { elementId: toEl.id, anchor: { x: 0, y: 0 }, gap: 5 } : null,
        label: labelStr.trim() ? { text: labelStr.trim(), fontSize: 13 } : undefined,
        tone,
        color: typeof raw.color === "string" ? raw.color : tc.edge,
        strokeWidth: Math.max(1, num(raw.strokeWidth, hasBackgroundImage ? 2.5 : 1.8)),
        strokeStyle: parseStrokeStyle(raw.strokeStyle ?? raw.style, "solid"),
        rotation: num(raw.rotation, 0),
        opacity: Math.max(0.05, Math.min(1, num(raw.opacity, 1))),
        seed: optNum(raw.seed) ?? hashElementSeed(id),
      },
      pts,
    );
    created.push(line);
  }

  return created;
}

/**
 * 将 JSON 字符串或对象统一编译为可渲染、可编辑的 `SketchDocument`。
 * 支持原生 `SketchDocument`、`.excalidraw` v2 以及 Agent 声明式 `SketchSpec`。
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
  const hostDark = Boolean(options?.hostDark);

  // 1. 原生 SketchDocument（含历史编辑保存版本）
  if (isNativeSketchDocument(parsed)) {
    const doc = parsed as unknown as SketchDocument;
    const { bg, warning } = await resolveBackground(
      doc.backgroundImage,
      options?.resolveBackgroundImage,
    );
    const effectiveStyle =
      options?.overrideStyle ?? normalizeSketchStyle(doc.style) ?? defaultStyle;
    const nextDoc: SketchDocument = {
      ...doc,
      style: effectiveStyle,
      backgroundImage: bg,
    };
    if (bg) {
      const fitted = fitBackgroundCanvasSize(bg.naturalWidth, bg.naturalHeight, bg.rotate);
      if (!doc.width || !doc.height) {
        nextDoc.width = fitted.width;
        nextDoc.height = fitted.height;
      }
    }
    return { document: nextDoc, warning };
  }

  // 2. 标准 Excalidraw v2 文件
  if (isExcalidrawDocument(parsed)) {
    const doc = importSketchFromJson(
      typeof rawInput === "string" ? rawInput : JSON.stringify(parsed),
    );
    return {
      document: {
        ...doc,
        style: options?.overrideStyle ?? defaultStyle,
      },
    };
  }

  // 3. Agent 声明式 SketchSpec
  const spec = parsed as SketchSpec;
  const effectiveStyle = options?.overrideStyle ?? normalizeSketchStyle(spec.style) ?? defaultStyle;
  const { bg, warning } = await resolveBackground(
    spec.backgroundImage,
    options?.resolveBackgroundImage,
  );

  let canvasW = num(spec.width, 1200);
  let canvasH = num(spec.height, 800);
  if (bg) {
    const fitted = fitBackgroundCanvasSize(bg.naturalWidth, bg.naturalHeight, bg.rotate);
    canvasW = fitted.width;
    canvasH = fitted.height;
  }

  const hasGraph =
    (Array.isArray(spec.nodes) && spec.nodes.length > 0) ||
    (Array.isArray(spec.groups) && spec.groups.length > 0);
  const needsAutoLayout =
    hasGraph &&
    (Boolean(parseLayoutDirection(spec.layout)) ||
      (spec.nodes ?? []).some((n) => optNum(n.x) === undefined || optNum(n.y) === undefined));

  let elements: SketchElement[] = [];
  if (needsAutoLayout) {
    elements = await layoutGraphSpec(spec, effectiveStyle, hostDark);
  } else if (hasGraph) {
    // 显式给了坐标的 nodes/edges 转交自由构图归一化
    const pseudo: Record<string, unknown>[] = [
      ...(spec.groups ?? []).map((g) => ({ kind: "frame", ...g })),
      ...(spec.nodes ?? []).map((n) => ({ kind: "box", ...n })),
      ...(spec.edges ?? []).map((e) => ({ kind: "arrow", ...e })),
    ];
    elements = compileFreeformElements(pseudo, {
      normalized: spec.coords === "normalized",
      canvasW,
      canvasH,
      hasBackgroundImage: Boolean(bg),
      preset: effectiveStyle,
      hostDark,
      existingElements: [],
    });
  }

  if (Array.isArray(spec.elements) && spec.elements.length > 0) {
    const freeform = compileFreeformElements(spec.elements, {
      normalized: spec.coords === "normalized",
      canvasW,
      canvasH,
      hasBackgroundImage: Boolean(bg),
      preset: effectiveStyle,
      hostDark,
      existingElements: elements,
    });
    elements = [...elements, ...freeform];
  }

  const background: CanvasBackground =
    spec.background === "white" ||
    spec.background === "grid" ||
    spec.background === "dark" ||
    spec.background === "transparent" ||
    spec.background === "auto"
      ? spec.background
      : bg
        ? "white"
        : "auto";

  return {
    document: {
      version: 1,
      title: typeof spec.title === "string" && spec.title.trim() ? spec.title.trim() : undefined,
      style: effectiveStyle,
      canvasMode: bg ? "fixed" : "infinite",
      width: canvasW,
      height: canvasH,
      background,
      backgroundColor: typeof spec.backgroundColor === "string" ? spec.backgroundColor : undefined,
      backgroundImage: bg,
      elements,
    },
    warning,
  };
}

/**
 * 对画板中现有的框/分组/绑定箭头执行一键 ELK 重新排版（供画板编辑器顶栏「Auto layout」使用）。
 * 保留未参与拓扑的手绘涂鸦、独立文本与标注，仅整齐重排拓扑节点、分组与绑定连线。
 */
export async function autoLayoutDocument(
  doc: SketchDocument,
  direction: LayoutDirection = "LR",
  hostDark = false,
): Promise<SketchDocument> {
  const boxes = doc.elements.filter((el): el is BoxShapeElement => el.kind === "box");
  if (boxes.length < 2) return doc;
  const frames = doc.elements.filter((el): el is FrameElement => el.kind === "frame");
  const boxIds = new Set(boxes.map((b) => b.id));
  const boundLines = doc.elements.filter(
    (el): el is LineElement =>
      el.kind === "line" &&
      Boolean(el.startBinding && boxIds.has(el.startBinding.elementId)) &&
      Boolean(el.endBinding && boxIds.has(el.endBinding.elementId)),
  );
  const usedIds = new Set<string>([
    ...boxes.map((b) => b.id),
    ...frames.map((f) => f.id),
    ...boundLines.map((l) => l.id),
  ]);
  const others = doc.elements.filter((el) => !usedIds.has(el.id));

  // 判断每个 box 落在哪个最小包裹 frame 内，还原分组关系
  const findSmallestParentFrame = (b: BoxShapeElement): string | undefined => {
    const cx = b.x + b.width / 2;
    const cy = b.y + b.height / 2;
    let best: FrameElement | undefined;
    let bestArea = Number.POSITIVE_INFINITY;
    for (const f of frames) {
      if (cx >= f.x && cx <= f.x + f.width && cy >= f.y && cy <= f.y + f.height) {
        const area = f.width * f.height;
        if (area < bestArea) {
          bestArea = area;
          best = f;
        }
      }
    }
    return best?.id;
  };

  const spec: SketchSpec = {
    layout: direction,
    groups: frames.map((f) => ({
      id: f.id,
      title: f.title,
      tone: f.tone,
      color: f.color,
      fillColor: f.fillColor,
      dashed: f.strokeStyle !== "solid",
    })),
    nodes: boxes.map((b) => ({
      id: b.id,
      label: b.boundText?.text ?? "",
      sublabel: b.sublabel,
      shape: b.shape,
      tone: b.tone,
      color: b.color,
      fillColor: b.fillColor,
      fillMode: b.fillMode,
      strokeStyle: b.strokeStyle,
      cornerStyle: b.cornerStyle,
      strokeWidth: b.strokeWidth,
      fontSize: b.boundText?.fontSize,
      fontFamily: b.boundText?.fontFamily,
      group: findSmallestParentFrame(b),
      width: b.width,
      height: b.height,
    })),
    edges: boundLines.flatMap((l) =>
      l.startBinding && l.endBinding
        ? [
            {
              id: l.id,
              from: l.startBinding.elementId,
              to: l.endBinding.elementId,
              label: l.label?.text,
              tone: l.tone,
              color: l.color,
              arrowType: l.arrowType,
              strokeStyle: l.strokeStyle,
              strokeWidth: l.strokeWidth,
              startArrowhead: l.startArrowhead,
              endArrowhead: l.endArrowhead,
            },
          ]
        : [],
    ),
  };

  const laid = await layoutGraphSpec(spec, doc.style ?? "hand-drawn", hostDark);
  return {
    ...doc,
    elements: [...laid, ...others],
  };
}
