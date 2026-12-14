// 画板双层交互画布：
// - 静态层（staticCanvas）：渲染背景/网格、底图与已落定元素（支持无限画布与固定画幅双模式）；
// - 交互层（overlayCanvas）：60fps 实时笔迹/形状/折线预览、选框/多选旋转与角度标、智能对齐线、
//   箭头锚点高亮、拐点/引线手柄、裁剪框与吸管预览；
// - 统一内联编辑器：支持独立文字、图形内嵌绑定文字、箭头中点标签与序号圆标改号。

import { nanoid } from "nanoid";
import {
  type PointerEvent,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { cn } from "@/lib/utils";
import {
  boundsContains,
  boundsIntersect,
  colorLuminance,
  constrainLineEnd,
  drawElement,
  drawSpotlightOverlay,
  getBoundsCenter,
  getElementLocalBounds,
  getElementWorldBounds,
  getLineLabelCenter,
  getLineRenderPoints,
  hitTestElement,
  layoutTextLines,
  measureTextBounds,
  pointInBounds,
  recognizeDrawnShape,
  renderDocument,
  resizeElementInBounds,
  resolveCanvasBgHex,
  resolveFontFamily,
  resolveTextPillPalette,
  rotateElementAround,
  rotatePoint,
  segmentHitsElement,
  snapAngle,
  splitStrokeByEraser,
  TEXT_LINE_HEIGHT_RATIO,
  translateElement,
  unionBounds,
} from "./geometry";
import {
  type BindingCandidate,
  computeMoveSnap,
  findBindingTarget,
  type SnapGuide,
  snapPointToGrid,
  syncBoundArrows,
} from "./snapping";
import { expandSelectionWithGroups } from "./style-utils";
import { hashElementSeed, type SketchStylePreset } from "./theme";
import {
  type Arrowhead,
  type ArrowType,
  type Bounds,
  type BoxShapeElement,
  type BrushKind,
  type CalloutElement,
  type CornerStyle,
  type EraserMode,
  type FillMode,
  type FontFamily,
  type FrameElement,
  type FreehandElement,
  getEffectiveBackgroundDimensions,
  getLinePoints,
  type ImageCrop,
  type ImageElement,
  isInfiniteCanvas,
  type LineBinding,
  type LineElement,
  nextCalloutNumber,
  type Point,
  type RedactElement,
  type RedactMode,
  type SelectionMode,
  type SketchDocument,
  type SketchElement,
  type SketchTool,
  type SpotlightElement,
  type StrokePoint,
  type StrokeStyle,
  type TextAlign,
  type TextElement,
  type WheelMode,
  withLinePoints,
} from "./types";

export const MIN_ZOOM = 0.15;
export const MAX_ZOOM = 5;
const HANDLE_HIT_PX = 10;
const ROTATE_OFFSET_PX = 28;
const SAFE_PAD_X = 96;
const SAFE_PAD_Y = 128;

type ResizeHandle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

export type ViewTransform = { zoom: number; panX: number; panY: number };

export type CanvasStageMetrics = {
  stageWidth: number;
  stageHeight: number;
  fitScale: number;
  scale: number;
  paperLeft: number;
  paperTop: number;
  visibleBounds: Bounds;
};

export type SketchCanvasHandle = {
  /** 将指定逻辑包围盒居中并缩放到合适比例（用于 Zoom to fit / Zoom to selection）。 */
  zoomToBounds: (bounds: Bounds, paddingPx?: number) => void;
  /** 将逻辑坐标点平移到舞台正中（用于小地图点击/拖动定位）。 */
  centerOnPoint: (canvasPt: Point) => void;
  /** 打开当前单选元素的内联文字编辑器（Enter 快捷键触发）。 */
  openEditorForSelection: () => boolean;
  /** 进入指定图片元素或底图的原地裁剪模式。 */
  startCrop: (target: { kind: "background" } | { kind: "image"; elementId: string }) => void;
  /** 读取当前视口几何指标。 */
  getMetrics: () => CanvasStageMetrics;
};

type Interaction =
  | { kind: "pan"; pointerId: number; lastX: number; lastY: number }
  | {
      kind: "stroke";
      pointerId: number;
      element: FreehandElement;
      startPoint: Point;
      draw2shape: boolean;
    }
  | {
      kind: "box";
      pointerId: number;
      start: Point;
      element: BoxShapeElement | FrameElement | RedactElement | SpotlightElement;
    }
  | {
      kind: "line";
      pointerId: number;
      start: Point;
      element: LineElement;
      dragging: boolean;
    }
  | {
      kind: "callout";
      pointerId: number;
      element: CalloutElement;
    }
  | {
      kind: "erase-object";
      pointerId: number;
      lastPoint: Point;
      trail: Point[];
      erasedIds: Set<string>;
    }
  | {
      kind: "erase-partial";
      pointerId: number;
      lastPoint: Point;
      trail: Point[];
      changed: boolean;
      erasedObjectIds: Set<string>;
    }
  | {
      kind: "move";
      pointerId: number;
      start: Point;
      baseElements: SketchElement[];
      activeIds: string[];
      initialBounds: Bounds;
      moved: boolean;
    }
  | {
      kind: "resize";
      pointerId: number;
      handle: ResizeHandle;
      initialBounds: Bounds;
      rotation: number;
      center: Point;
      baseElements: SketchElement[];
      activeIds: string[];
      preserveAspect: boolean;
      textWidthOnly: boolean;
      changed: boolean;
    }
  | {
      kind: "rotate";
      pointerId: number;
      activeIds: string[];
      center: Point;
      startPointerAngle: number;
      baseElements: SketchElement[];
      singleInitialRotation: number | null;
      currentDeg: number;
      changed: boolean;
    }
  | {
      kind: "line-point";
      pointerId: number;
      elementId: string;
      pointIndex: number;
      baseElements: SketchElement[];
      changed: boolean;
    }
  | {
      kind: "line-midpoint-pending";
      pointerId: number;
      elementId: string;
      insertIndex: number;
      point: Point;
      startRaw: Point;
      baseElements: SketchElement[];
    }
  | {
      kind: "callout-pointer";
      pointerId: number;
      elementId: string;
      baseElements: SketchElement[];
      changed: boolean;
    }
  | {
      kind: "marquee";
      pointerId: number;
      start: Point;
      current: Point;
      additive: boolean;
      deepSelect: boolean;
      initialSelection: string[];
    }
  | {
      kind: "crop-drag";
      pointerId: number;
      mode: "move" | ResizeHandle;
      start: Point;
      initialRect: Bounds;
    };

type PolylineBuildState = {
  element: LineElement;
  previewPoint: Point;
};

type InlineEditorState =
  | {
      kind: "standalone";
      elementId: string | null;
      x: number;
      y: number;
      value: string;
      width?: number;
    }
  | { kind: "bound-box"; elementId: string; value: string }
  | { kind: "line-label"; elementId: string; value: string }
  | { kind: "frame-title"; elementId: string; value: string }
  | { kind: "callout-number"; elementId: string; value: string };

type CropSession = {
  target: { kind: "background" } | { kind: "image"; elementId: string };
  /** 逻辑画布空间中的整张未裁区域（用于边界钳制）。 */
  fullBounds: Bounds;
  /** 逻辑画布空间中当前的裁剪框。 */
  cropRect: Bounds;
};

export type SketchCanvasProps = {
  ref?: React.Ref<SketchCanvasHandle>;
  document: SketchDocument;
  stylePreset?: SketchStylePreset;
  hostDark?: boolean;
  tool: SketchTool;
  toolLocked: boolean;
  brushKind: BrushKind;
  color: string;
  fillColor: string;
  strokeSize: number;
  fontSize: number;
  fontFamily: FontFamily;
  textAlign: TextAlign;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
  cornerStyle: CornerStyle;
  arrowType: ArrowType;
  startArrowhead: Arrowhead;
  endArrowhead: Arrowhead;
  opacity: number;
  textPill: boolean;
  eraserMode: EraserMode;
  redactMode: RedactMode;
  redactIntensity: number;
  spotlightShape: "rect" | "ellipse";
  spotlightDim: number;
  showGrid: boolean;
  snapObjects: boolean;
  snapGrid: boolean;
  arrowBinding: boolean;
  selectionMode: SelectionMode;
  wheelMode: WheelMode;
  eyedropperActive: boolean;
  selectedIds: string[];
  spacePressed: boolean;
  view: ViewTransform;
  imageCache: Map<string, HTMLImageElement>;
  imageRevision: number;
  onChangeView: (updater: (prev: ViewTransform) => ViewTransform) => void;
  onChangeSelection: (ids: string[]) => void;
  onPreviewDocument: (next: SketchDocument) => void;
  onCommitDocument: (next: SketchDocument, prev?: SketchDocument) => void;
  onAutoSwitchToSelect: () => void;
  onEditingTextChange: (editing: boolean) => void;
  onSyncTextStyle: (style: {
    color: string;
    fontSize: number;
    fontFamily: FontFamily;
    align: TextAlign;
    pill: boolean;
  }) => void;
  onPickEyedropperColor: (hex: string) => void;
  onMetricsChange?: (metrics: CanvasStageMetrics) => void;
  onContextTarget?: (canvasPt: Point, hitId: string | null) => void;
};

export function clampZoom(z: number): number {
  return Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, Math.round(z * 100) / 100));
}

function handlePositions(b: Bounds): Record<ResizeHandle, Point> {
  return {
    nw: { x: b.x, y: b.y },
    n: { x: b.x + b.width / 2, y: b.y },
    ne: { x: b.x + b.width, y: b.y },
    e: { x: b.x + b.width, y: b.y + b.height / 2 },
    se: { x: b.x + b.width, y: b.y + b.height },
    s: { x: b.x + b.width / 2, y: b.y + b.height },
    sw: { x: b.x, y: b.y + b.height },
    w: { x: b.x, y: b.y + b.height / 2 },
  };
}

function resizeBoundsByHandle(
  initial: Bounds,
  handle: ResizeHandle,
  point: Point,
  keepAspect: boolean,
  fromCenter: boolean,
): Bounds {
  let left = initial.x;
  let right = initial.x + initial.width;
  let top = initial.y;
  let bottom = initial.y + initial.height;
  const cx = initial.x + initial.width / 2;
  const cy = initial.y + initial.height / 2;

  if (fromCenter) {
    const halfW =
      handle.includes("w") || handle.includes("e")
        ? Math.max(4, Math.abs(point.x - cx))
        : initial.width / 2;
    const halfH =
      handle.includes("n") || handle.includes("s")
        ? Math.max(4, Math.abs(point.y - cy))
        : initial.height / 2;
    left = cx - halfW;
    right = cx + halfW;
    top = cy - halfH;
    bottom = cy + halfH;
  } else {
    if (handle.includes("w")) left = Math.min(point.x, right - 8);
    if (handle.includes("e")) right = Math.max(point.x, left + 8);
    if (handle.includes("n")) top = Math.min(point.y, bottom - 8);
    if (handle.includes("s")) bottom = Math.max(point.y, top + 8);
  }

  let width = Math.max(8, right - left);
  let height = Math.max(8, bottom - top);

  if (keepAspect && initial.width > 0 && initial.height > 0) {
    const ratio = initial.width / initial.height;
    const isCorner = handle.length === 2;
    if (isCorner) {
      if (width / height > ratio) {
        width = height * ratio;
      } else {
        height = width / ratio;
      }
      if (fromCenter) {
        left = cx - width / 2;
        top = cy - height / 2;
      } else {
        if (handle.includes("w")) left = right - width;
        if (handle.includes("n")) top = bottom - height;
      }
    } else if (handle === "e" || handle === "w") {
      height = width / ratio;
      top = cy - height / 2;
    } else {
      width = height * ratio;
      left = cx - width / 2;
    }
  }

  return { x: left, y: top, width, height };
}

function rgbToHex(r: number, g: number, b: number): string {
  const hex = (n: number) =>
    Math.max(0, Math.min(255, Math.round(n)))
      .toString(16)
      .padStart(2, "0");
  return `#${hex(r)}${hex(g)}${hex(b)}`;
}

export function SketchCanvas({
  ref,
  document: doc,
  stylePreset,
  hostDark = false,
  tool,
  toolLocked,
  brushKind,
  color,
  fillColor,
  strokeSize,
  fontSize,
  fontFamily,
  textAlign,
  fillMode,
  strokeStyle,
  cornerStyle,
  arrowType,
  startArrowhead,
  endArrowhead,
  opacity,
  textPill,
  eraserMode,
  redactMode,
  redactIntensity,
  spotlightShape,
  spotlightDim,
  showGrid,
  snapObjects,
  snapGrid,
  arrowBinding,
  selectionMode,
  wheelMode,
  eyedropperActive,
  selectedIds,
  spacePressed,
  view,
  imageCache,
  imageRevision,
  onChangeView,
  onChangeSelection,
  onPreviewDocument,
  onCommitDocument,
  onAutoSwitchToSelect,
  onEditingTextChange,
  onSyncTextStyle,
  onPickEyedropperColor,
  onMetricsChange,
  onContextTarget,
}: SketchCanvasProps) {
  const stageRef = useRef<HTMLDivElement>(null);
  const staticCanvasRef = useRef<HTMLCanvasElement>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const [stageSize, setStageSize] = useState({ width: 960, height: 640 });
  const [editor, setEditor] = useState<InlineEditorState | null>(null);
  const [erasingIds, setErasingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [cursorStyle, setCursorStyle] = useState<string>("crosshair");
  const [cropSession, setCropSession] = useState<CropSession | null>(null);

  const effectiveStyle: SketchStylePreset = stylePreset ?? doc.style ?? "hand-drawn";
  const stylePresetRef = useRef<SketchStylePreset>(effectiveStyle);
  stylePresetRef.current = effectiveStyle;
  const hostDarkRef = useRef(hostDark);
  hostDarkRef.current = hostDark;

  const interactionRef = useRef<Interaction | null>(null);
  const polylineRef = useRef<PolylineBuildState | null>(null);
  const snapGuidesRef = useRef<SnapGuide[]>([]);
  const bindingHighlightRef = useRef<BindingCandidate | null>(null);
  const altCycleRef = useRef<{ pt: Point; index: number }>({ pt: { x: 0, y: 0 }, index: 0 });
  const beforeDragDocRef = useRef<SketchDocument | null>(null);
  const docRef = useRef(doc);
  docRef.current = doc;
  const editorRef = useRef<InlineEditorState | null>(null);
  editorRef.current = editor;
  const cropRef = useRef<CropSession | null>(null);
  cropRef.current = cropSession;
  const textStyleRef = useRef({ color, fontSize, fontFamily, align: textAlign, pill: textPill });
  textStyleRef.current = { color, fontSize, fontFamily, align: textAlign, pill: textPill };
  const hoverPointRef = useRef<Point | null>(null);
  const overlayRafRef = useRef<number | null>(null);

  const infinite = isInfiniteCanvas(doc);

  useEffect(() => {
    onEditingTextChange(editor !== null || cropSession !== null);
  }, [editor, cropSession, onEditingTextChange]);

  // 监测舞台尺寸
  useLayoutEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const update = () => {
      setStageSize({ width: Math.max(1, el.clientWidth), height: Math.max(1, el.clientHeight) });
    };
    update();
    const observer = new ResizeObserver(update);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // 视口几何参数（无限画布按 1:1 逻辑基准缩放，固定画幅/底图按舞台自适应）
  const layout = useMemo(() => {
    const padX = stageSize.width < 640 ? 48 : SAFE_PAD_X;
    const padY = stageSize.width < 640 ? 156 : SAFE_PAD_Y;
    const availW = Math.max(120, stageSize.width - padX);
    const availH = Math.max(120, stageSize.height - padY);
    const fitScale = infinite ? 1 : Math.min(availW / doc.width, availH / doc.height);
    const scale = fitScale * view.zoom;
    const paperWidth = doc.width * scale;
    const paperHeight = doc.height * scale;
    const paperLeft = stageSize.width / 2 + view.panX - paperWidth / 2;
    const paperTop = stageSize.height / 2 + view.panY - paperHeight / 2;
    const visibleBounds: Bounds = {
      x: -paperLeft / scale,
      y: -paperTop / scale,
      width: stageSize.width / scale,
      height: stageSize.height / scale,
    };
    return {
      stageWidth: stageSize.width,
      stageHeight: stageSize.height,
      fitScale,
      scale,
      paperLeft,
      paperTop,
      paperWidth,
      paperHeight,
      visibleBounds,
    };
  }, [
    stageSize.width,
    stageSize.height,
    doc.width,
    doc.height,
    view.zoom,
    view.panX,
    view.panY,
    infinite,
  ]);

  const layoutRef = useRef(layout);
  layoutRef.current = layout;

  useEffect(() => {
    onMetricsChange?.(layout);
  }, [layout, onMetricsChange]);

  const clientToCanvas = useCallback((clientX: number, clientY: number): Point => {
    const rect = stageRef.current?.getBoundingClientRect();
    const { paperLeft, paperTop, scale } = layoutRef.current;
    if (!rect || scale <= 0) return { x: 0, y: 0 };
    return {
      x: (clientX - rect.left - paperLeft) / scale,
      y: (clientY - rect.top - paperTop) / scale,
    };
  }, []);

  const canvasToStage = useCallback((pt: Point): Point => {
    const { paperLeft, paperTop, scale } = layoutRef.current;
    return {
      x: paperLeft + pt.x * scale,
      y: paperTop + pt.y * scale,
    };
  }, []);

  const getImage = useCallback((src: string) => imageCache.get(src) ?? null, [imageCache]);

  // 提交或取消当前裁剪会话
  const applyCropSession = useCallback(() => {
    const session = cropRef.current;
    if (!session) return;
    setCropSession(null);
    const cur = docRef.current;
    const rect = session.cropRect;
    const full = session.fullBounds;
    if (rect.width < 12 || rect.height < 12) return;

    if (session.target.kind === "image") {
      const targetId = session.target.elementId;
      const el = cur.elements.find(
        (item): item is ImageElement => item.id === targetId && item.kind === "image",
      );
      if (!el) return;
      const baseCrop: ImageCrop = el.crop ?? {
        x: 0,
        y: 0,
        width: el.naturalWidth,
        height: el.naturalHeight,
      };
      const scaleX = baseCrop.width / Math.max(1, full.width);
      const scaleY = baseCrop.height / Math.max(1, full.height);
      const nextCrop: ImageCrop = {
        x: Math.max(0, Math.round(baseCrop.x + (rect.x - full.x) * scaleX)),
        y: Math.max(0, Math.round(baseCrop.y + (rect.y - full.y) * scaleY)),
        width: Math.max(8, Math.round(rect.width * scaleX)),
        height: Math.max(8, Math.round(rect.height * scaleY)),
      };
      const nextElements = syncBoundArrows(
        cur.elements.map((item) =>
          item.id === targetId && item.kind === "image"
            ? {
                ...item,
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                crop: nextCrop,
              }
            : item,
        ),
        new Set([targetId]),
      );
      onCommitDocument({ ...cur, elements: nextElements });
      return;
    }

    // 底图原地裁剪：同步平移全部已有矢量元素，保持相对底图内容零偏移
    if (!cur.backgroundImage) return;
    const bg = cur.backgroundImage;
    const baseCrop: ImageCrop = bg.crop ?? {
      x: 0,
      y: 0,
      width: bg.naturalWidth,
      height: bg.naturalHeight,
    };
    // 将画布坐标中的裁剪框反算回未旋转原图坐标
    const relX = Math.max(0, Math.min(1, rect.x / Math.max(1, cur.width)));
    const relY = Math.max(0, Math.min(1, rect.y / Math.max(1, cur.height)));
    const relW = Math.max(0.02, Math.min(1 - relX, rect.width / Math.max(1, cur.width)));
    const relH = Math.max(0.02, Math.min(1 - relY, rect.height / Math.max(1, cur.height)));

    let nextCrop: ImageCrop;
    if (bg.rotate === 0) {
      nextCrop = {
        x: Math.round(baseCrop.x + relX * baseCrop.width),
        y: Math.round(baseCrop.y + relY * baseCrop.height),
        width: Math.max(8, Math.round(relW * baseCrop.width)),
        height: Math.max(8, Math.round(relH * baseCrop.height)),
      };
    } else if (bg.rotate === 90) {
      nextCrop = {
        x: Math.round(baseCrop.x + relY * baseCrop.width),
        y: Math.round(baseCrop.y + (1 - relX - relW) * baseCrop.height),
        width: Math.max(8, Math.round(relH * baseCrop.width)),
        height: Math.max(8, Math.round(relW * baseCrop.height)),
      };
    } else if (bg.rotate === 180) {
      nextCrop = {
        x: Math.round(baseCrop.x + (1 - relX - relW) * baseCrop.width),
        y: Math.round(baseCrop.y + (1 - relY - relH) * baseCrop.height),
        width: Math.max(8, Math.round(relW * baseCrop.width)),
        height: Math.max(8, Math.round(relH * baseCrop.height)),
      };
    } else {
      nextCrop = {
        x: Math.round(baseCrop.x + (1 - relY - relH) * baseCrop.width),
        y: Math.round(baseCrop.y + relX * baseCrop.height),
        width: Math.max(8, Math.round(relH * baseCrop.width)),
        height: Math.max(8, Math.round(relW * baseCrop.height)),
      };
    }

    const nextBg = { ...bg, crop: nextCrop };
    const nextDim = getEffectiveBackgroundDimensions(nextBg);
    const scaleX = nextDim.width / Math.max(1, rect.width);
    const scaleY = nextDim.height / Math.max(1, rect.height);
    const shifted = cur.elements.map((el) => {
      const moved = translateElement(el, -rect.x, -rect.y);
      if (Math.abs(scaleX - 1) < 0.01 && Math.abs(scaleY - 1) < 0.01) return moved;
      return resizeElementInBounds(
        moved,
        { x: 0, y: 0, width: rect.width, height: rect.height },
        { x: 0, y: 0, width: nextDim.width, height: nextDim.height },
      );
    });
    onCommitDocument({
      ...cur,
      width: nextDim.width,
      height: nextDim.height,
      backgroundImage: nextBg,
      elements: shifted,
    });
    onChangeView(() => ({ zoom: 1, panX: 0, panY: 0 }));
  }, [onCommitDocument, onChangeView]);

  // 打开当前选中元素的内联编辑器
  const openEditorForElement = useCallback(
    (el: SketchElement): boolean => {
      if (el.locked) return false;
      if (el.kind === "text") {
        onSyncTextStyle({
          color: el.color,
          fontSize: el.fontSize,
          fontFamily: el.fontFamily ?? "sans",
          align: el.align ?? "left",
          pill: el.pill,
        });
        setEditor({
          kind: "standalone",
          elementId: el.id,
          x: el.x,
          y: el.y,
          value: el.text,
          width: el.width,
        });
        onChangeSelection([el.id]);
        return true;
      }
      if (el.kind === "box") {
        setEditor({
          kind: "bound-box",
          elementId: el.id,
          value: el.boundText?.text ?? "",
        });
        onChangeSelection([el.id]);
        return true;
      }
      if (el.kind === "line") {
        setEditor({
          kind: "line-label",
          elementId: el.id,
          value: el.label?.text ?? "",
        });
        onChangeSelection([el.id]);
        return true;
      }
      if (el.kind === "frame") {
        setEditor({
          kind: "frame-title",
          elementId: el.id,
          value: el.title ?? "",
        });
        onChangeSelection([el.id]);
        return true;
      }
      if (el.kind === "callout") {
        setEditor({
          kind: "callout-number",
          elementId: el.id,
          value: String(el.number),
        });
        onChangeSelection([el.id]);
        return true;
      }
      return false;
    },
    [onChangeSelection, onSyncTextStyle],
  );

  // 向父组件暴露命令式方法（Zoom to bounds / Center / Enter 编辑 / 裁剪）
  useImperativeHandle(
    ref,
    () => ({
      zoomToBounds(bounds: Bounds, paddingPx = 88) {
        const curLayout = layoutRef.current;
        const availW = Math.max(120, curLayout.stageWidth - paddingPx * 2);
        const availH = Math.max(120, curLayout.stageHeight - paddingPx * 2);
        const desiredScale = Math.min(
          availW / Math.max(1, bounds.width),
          availH / Math.max(1, bounds.height),
        );
        const nextZoom = clampZoom(desiredScale / Math.max(0.01, curLayout.fitScale));
        const nextScale = curLayout.fitScale * nextZoom;
        const bc = getBoundsCenter(bounds);
        const docCenter = { x: docRef.current.width / 2, y: docRef.current.height / 2 };
        onChangeView(() => ({
          zoom: nextZoom,
          panX: (docCenter.x - bc.x) * nextScale,
          panY: (docCenter.y - bc.y) * nextScale,
        }));
      },
      centerOnPoint(canvasPt: Point) {
        const curLayout = layoutRef.current;
        const docCenter = { x: docRef.current.width / 2, y: docRef.current.height / 2 };
        onChangeView((prev) => ({
          ...prev,
          panX: (docCenter.x - canvasPt.x) * curLayout.scale,
          panY: (docCenter.y - canvasPt.y) * curLayout.scale,
        }));
      },
      openEditorForSelection() {
        if (selectedIds.length !== 1) return false;
        const el = docRef.current.elements.find((item) => item.id === selectedIds[0]);
        if (!el) return false;
        if (el.kind === "image" && !el.locked) {
          setCropSession({
            target: { kind: "image", elementId: el.id },
            fullBounds: { x: el.x, y: el.y, width: el.width, height: el.height },
            cropRect: { x: el.x, y: el.y, width: el.width, height: el.height },
          });
          return true;
        }
        return openEditorForElement(el);
      },
      startCrop(target) {
        const cur = docRef.current;
        if (target.kind === "background") {
          if (!cur.backgroundImage) return;
          const b: Bounds = { x: 0, y: 0, width: cur.width, height: cur.height };
          setCropSession({ target, fullBounds: b, cropRect: { ...b } });
          return;
        }
        const img = cur.elements.find(
          (item): item is ImageElement => item.id === target.elementId && item.kind === "image",
        );
        if (!img || img.locked) return;
        const b: Bounds = { x: img.x, y: img.y, width: img.width, height: img.height };
        setCropSession({ target, fullBounds: b, cropRect: { ...b } });
      },
      getMetrics() {
        return layoutRef.current;
      },
    }),
    [selectedIds, onChangeView, openEditorForElement],
  );

  // 滚轮缩放/平移（智能区分鼠标滚轮与触控板双指滚动，支持偏好覆盖）
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      if (event.deltaY === 0 && event.deltaX === 0) return;
      const rect = stage.getBoundingClientRect();

      let shouldZoom = event.ctrlKey || event.metaKey;
      if (!shouldZoom) {
        if (wheelMode === "zoom") {
          shouldZoom = true;
        } else if (wheelMode === "pan") {
          shouldZoom = false;
        } else {
          // auto：仅把经典离散步进鼠标滚轮（按行滚动或无横向偏移且大整数步进）视为缩放，其余双指平滑滚动全部平移
          const looksLikeMouseWheel =
            event.deltaMode === 1 ||
            (event.deltaX === 0 && Math.abs(event.deltaY) >= 48 && Number.isInteger(event.deltaY));
          shouldZoom = looksLikeMouseWheel;
        }
      }

      if (!shouldZoom) {
        onChangeView((prev) => ({
          ...prev,
          panX: prev.panX - event.deltaX,
          panY: prev.panY - event.deltaY,
        }));
        return;
      }

      // 触控板捏合（ctrlKey）按实际 deltaY 平滑缩放，鼠标滚轮按清晰步进缩放
      const factor =
        event.ctrlKey || event.metaKey
          ? Math.exp(-event.deltaY * 0.008)
          : event.deltaY < 0
            ? 1.12
            : 1 / 1.12;
      onChangeView((prev) => {
        const nextZoom = clampZoom(prev.zoom * factor);
        if (nextZoom === prev.zoom) return prev;
        const ratio = nextZoom / prev.zoom;
        const cx = event.clientX - (rect.left + rect.width / 2);
        const cy = event.clientY - (rect.top + rect.height / 2);
        return {
          zoom: nextZoom,
          panX: cx - (cx - prev.panX) * ratio,
          panY: cy - (cy - prev.panY) * ratio,
        };
      });
    };
    stage.addEventListener("wheel", handleWheel, { passive: false });
    return () => stage.removeEventListener("wheel", handleWheel);
  }, [onChangeView, wheelMode]);

  // 裁剪态 Esc / Enter 快捷键
  useEffect(() => {
    if (!cropSession) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Enter") {
        event.preventDefault();
        event.stopPropagation();
        applyCropSession();
      } else if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setCropSession(null);
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [cropSession, applyCropSession]);

  // 完成多段折线连续单击绘制
  const finishPolylineBuild = useCallback(
    (commit: boolean) => {
      const poly = polylineRef.current;
      if (!poly) return;
      polylineRef.current = null;
      bindingHighlightRef.current = null;
      const pts = getLinePoints(poly.element);
      if (commit && pts.length >= 2) {
        const nextDoc: SketchDocument = {
          ...docRef.current,
          elements: [...docRef.current.elements, poly.element],
        };
        onCommitDocument(nextDoc);
        onChangeSelection([poly.element.id]);
        if (!toolLocked) onAutoSwitchToSelect();
      }
    },
    [onCommitDocument, onChangeSelection, toolLocked, onAutoSwitchToSelect],
  );

  // 切走 line/arrow 工具或按 Enter/Esc 时结束连续折线绘制
  useEffect(() => {
    if (tool !== "arrow" && tool !== "line" && polylineRef.current) {
      finishPolylineBuild(true);
    }
  }, [tool, finishPolylineBuild]);

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!polylineRef.current) return;
      if (event.key === "Enter" || event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        finishPolylineBuild(event.key === "Enter");
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [finishPolylineBuild]);

  // 1. 静态层绘制
  const hiddenIds = useMemo(() => {
    if (editor?.kind === "standalone" && editor.elementId) {
      return new Set([editor.elementId]);
    }
    return undefined;
  }, [editor]);

  const hiddenBoundTextIds = useMemo(() => {
    if (editor && (editor.kind === "bound-box" || editor.kind === "line-label")) {
      return new Set([editor.elementId]);
    }
    return undefined;
  }, [editor]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: imageRevision 递增时图片已解码就绪，需要触发静态层重绘
  useEffect(() => {
    const canvas = staticCanvasRef.current;
    if (!canvas) return;
    const dpr = window.devicePixelRatio || 1;
    const w = Math.round(stageSize.width * dpr);
    const h = Math.round(stageSize.height * dpr);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, stageSize.width, stageSize.height);

    const { paperLeft, paperTop, paperWidth, paperHeight, scale, visibleBounds } = layout;

    if (infinite) {
      // 无限画布：全视口铺满背景与网格，无边界硬裁切
      ctx.save();
      ctx.translate(paperLeft, paperTop);
      ctx.scale(scale, scale);
      renderDocument(ctx, doc, getImage, {
        forExport: false,
        hiddenIds,
        hiddenBoundTextIds,
        dimmedIds: erasingIds.size > 0 ? erasingIds : undefined,
        renderBounds: visibleBounds,
        showGrid,
        stylePreset: effectiveStyle,
        hostDark,
      });
      ctx.restore();
      return;
    }

    // 固定画幅或底图模式：纸张轻阴影 + 发丝边框
    ctx.save();
    ctx.shadowColor = "rgba(0, 0, 0, 0.12)";
    ctx.shadowBlur = 24;
    ctx.shadowOffsetY = 6;
    ctx.fillStyle = resolveCanvasBgHex(doc, hostDark);
    ctx.fillRect(paperLeft, paperTop, paperWidth, paperHeight);
    ctx.restore();

    if (doc.backgroundImage) {
      // 底图模式允许在底图外侧留白区域画批注，不硬裁切元素，只给底图边界画清晰发丝参考框
      ctx.save();
      ctx.translate(paperLeft, paperTop);
      ctx.scale(scale, scale);
      renderDocument(ctx, doc, getImage, {
        forExport: false,
        hiddenIds,
        hiddenBoundTextIds,
        dimmedIds: erasingIds.size > 0 ? erasingIds : undefined,
        renderBounds: { x: 0, y: 0, width: doc.width, height: doc.height },
        showGrid,
        stylePreset: effectiveStyle,
        hostDark,
      });
      ctx.restore();
    } else {
      ctx.save();
      ctx.beginPath();
      ctx.rect(paperLeft, paperTop, paperWidth, paperHeight);
      ctx.clip();
      ctx.translate(paperLeft, paperTop);
      ctx.scale(scale, scale);
      renderDocument(ctx, doc, getImage, {
        forExport: false,
        hiddenIds,
        hiddenBoundTextIds,
        dimmedIds: erasingIds.size > 0 ? erasingIds : undefined,
        renderBounds: { x: 0, y: 0, width: doc.width, height: doc.height },
        showGrid,
        stylePreset: effectiveStyle,
        hostDark,
      });
      ctx.restore();
    }

    // 纸面/底图外发丝描边
    ctx.save();
    ctx.strokeStyle = "rgba(128, 128, 128, 0.28)";
    ctx.lineWidth = 1;
    ctx.strokeRect(paperLeft + 0.5, paperTop + 0.5, paperWidth - 1, paperHeight - 1);
    ctx.restore();
  }, [
    doc,
    infinite,
    stageSize,
    layout,
    getImage,
    hiddenIds,
    hiddenBoundTextIds,
    erasingIds,
    imageRevision,
    showGrid,
    effectiveStyle,
    hostDark,
  ]);

  // 2. 交互叠加层绘制（rAF 驱动，60fps 零 React 渲染压力）
  const paintOverlay = useCallback(() => {
    const canvas = overlayCanvasRef.current;
    if (!canvas) return;
    const dpr = window.devicePixelRatio || 1;
    const w = Math.round(stageSize.width * dpr);
    const h = Math.round(stageSize.height * dpr);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, stageSize.width, stageSize.height);

    const { paperLeft, paperTop, paperWidth, paperHeight, scale, visibleBounds } =
      layoutRef.current;
    const inter = interactionRef.current;
    const curDoc = docRef.current;
    const clipFixed = !isInfiniteCanvas(curDoc) && !curDoc.backgroundImage;

    // 实时绘制中的元素预览
    const previewEl =
      inter &&
      (inter.kind === "stroke" ||
        inter.kind === "box" ||
        inter.kind === "line" ||
        inter.kind === "callout")
        ? inter.element
        : polylineRef.current
          ? withLinePoints(polylineRef.current.element, [
              ...getLinePoints(polylineRef.current.element),
              polylineRef.current.previewPoint,
            ])
          : null;

    if (previewEl) {
      ctx.save();
      if (clipFixed) {
        ctx.beginPath();
        ctx.rect(paperLeft, paperTop, paperWidth, paperHeight);
        ctx.clip();
      }
      ctx.translate(paperLeft, paperTop);
      ctx.scale(scale, scale);
      if (previewEl.kind === "spotlight") {
        drawSpotlightOverlay(
          ctx,
          [previewEl],
          clipFixed ? { x: 0, y: 0, width: curDoc.width, height: curDoc.height } : visibleBounds,
        );
      } else if (previewEl.kind === "redact") {
        const b = getElementLocalBounds(previewEl);
        ctx.fillStyle = "rgba(39, 39, 42, 0.35)";
        ctx.strokeStyle = "#3b6ff5";
        ctx.lineWidth = 1.5 / scale;
        ctx.setLineDash([5 / scale, 4 / scale]);
        ctx.fillRect(b.x, b.y, b.width, b.height);
        ctx.strokeRect(b.x, b.y, b.width, b.height);
      } else {
        drawElement(ctx, previewEl, getImage, {
          elements: curDoc.elements,
          canvasBackground: curDoc.background,
          canvasBgColor: curDoc.backgroundColor,
          stylePreset: stylePresetRef.current,
          hostDark: hostDarkRef.current,
        });
      }
      ctx.restore();
    }

    // 箭头绑定目标高亮框与吸附点
    if (bindingHighlightRef.current) {
      const target = bindingHighlightRef.current.element;
      const local = getElementLocalBounds(target);
      const cStage = canvasToStage(getBoundsCenter(local));
      const sp = canvasToStage(bindingHighlightRef.current.snapPoint);
      ctx.save();
      ctx.translate(cStage.x, cStage.y);
      if (target.rotation) ctx.rotate(target.rotation);
      ctx.strokeStyle = "rgba(59, 111, 245, 0.72)";
      ctx.lineWidth = 2;
      ctx.setLineDash([4, 3]);
      ctx.strokeRect(
        (-local.width * scale) / 2 - 4,
        (-local.height * scale) / 2 - 4,
        local.width * scale + 8,
        local.height * scale + 8,
      );
      ctx.restore();

      ctx.save();
      ctx.beginPath();
      ctx.arc(sp.x, sp.y, 5, 0, Math.PI * 2);
      ctx.fillStyle = "#3b6ff5";
      ctx.fill();
      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = 1.75;
      ctx.stroke();
      ctx.restore();
    }

    // 智能对齐参考线与等距间距标尺
    if (snapGuidesRef.current.length > 0) {
      ctx.save();
      for (const g of snapGuidesRef.current) {
        if (g.kind === "line") {
          const a =
            g.axis === "x"
              ? canvasToStage({ x: g.value, y: g.start })
              : canvasToStage({ x: g.start, y: g.value });
          const b =
            g.axis === "x"
              ? canvasToStage({ x: g.value, y: g.end })
              : canvasToStage({ x: g.end, y: g.value });
          ctx.strokeStyle = "#ef4444";
          ctx.lineWidth = 1;
          ctx.setLineDash([4, 3]);
          ctx.beginPath();
          ctx.moveTo(a.x, a.y);
          ctx.lineTo(b.x, b.y);
          ctx.stroke();
        } else {
          const a =
            g.axis === "x"
              ? canvasToStage({ x: g.from, y: g.cross })
              : canvasToStage({ x: g.cross, y: g.from });
          const b =
            g.axis === "x"
              ? canvasToStage({ x: g.to, y: g.cross })
              : canvasToStage({ x: g.cross, y: g.to });
          ctx.strokeStyle = "#ef4444";
          ctx.lineWidth = 1;
          ctx.setLineDash([]);
          ctx.beginPath();
          ctx.moveTo(a.x, a.y);
          ctx.lineTo(b.x, b.y);
          ctx.stroke();
          // 间距数值胶囊
          const mx = (a.x + b.x) / 2;
          const my = (a.y + b.y) / 2;
          ctx.fillStyle = "#ef4444";
          ctx.beginPath();
          ctx.roundRect(mx - 14, my - 8, 28, 16, 4);
          ctx.fill();
          ctx.fillStyle = "#ffffff";
          ctx.font = "500 10px ui-monospace, monospace";
          ctx.textAlign = "center";
          ctx.textBaseline = "middle";
          ctx.fillText(g.label, mx, my + 0.5);
        }
      }
      ctx.restore();
    }

    // 橡皮擦轨迹与光标
    if (
      (inter?.kind === "erase-object" || inter?.kind === "erase-partial") &&
      inter.trail.length > 1
    ) {
      ctx.save();
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.strokeStyle =
        inter.kind === "erase-partial" ? "rgba(239, 68, 68, 0.32)" : "rgba(113, 113, 122, 0.35)";
      ctx.lineWidth = Math.max(8, strokeSize * 1.6 * scale);
      ctx.beginPath();
      const first = canvasToStage(inter.trail[0]);
      ctx.moveTo(first.x, first.y);
      for (let i = 1; i < inter.trail.length; i++) {
        const pt = canvasToStage(inter.trail[i]);
        ctx.lineTo(pt.x, pt.y);
      }
      ctx.stroke();
      ctx.restore();
    }

    if (tool === "eraser" && hoverPointRef.current && !spacePressed && !eyedropperActive) {
      const center = canvasToStage(hoverPointRef.current);
      const r = Math.max(6, strokeSize * 0.9 * scale);
      ctx.save();
      ctx.beginPath();
      ctx.arc(center.x, center.y, r, 0, Math.PI * 2);
      ctx.strokeStyle =
        eraserMode === "partial" ? "rgba(239, 68, 68, 0.8)" : "rgba(113, 113, 122, 0.75)";
      ctx.fillStyle = "rgba(255, 255, 255, 0.3)";
      ctx.lineWidth = 1.25;
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }

    // 框选虚线框
    if (inter?.kind === "marquee") {
      const a = canvasToStage(inter.start);
      const b = canvasToStage(inter.current);
      const x = Math.min(a.x, b.x);
      const y = Math.min(a.y, b.y);
      const mw = Math.abs(b.x - a.x);
      const mh = Math.abs(b.y - a.y);
      ctx.save();
      ctx.fillStyle = "rgba(59, 111, 245, 0.08)";
      ctx.strokeStyle = "#3b6ff5";
      ctx.lineWidth = 1;
      ctx.setLineDash([4, 3]);
      ctx.fillRect(x, y, mw, mh);
      ctx.strokeRect(x + 0.5, y + 0.5, mw, mh);
      ctx.restore();
    }

    // 裁剪覆盖层（贴图或底图原地裁剪）
    const activeCrop = cropRef.current;
    if (activeCrop) {
      const fullTL = canvasToStage({ x: activeCrop.fullBounds.x, y: activeCrop.fullBounds.y });
      const cropTL = canvasToStage({ x: activeCrop.cropRect.x, y: activeCrop.cropRect.y });
      const fw = activeCrop.fullBounds.width * scale;
      const fh = activeCrop.fullBounds.height * scale;
      const cw = activeCrop.cropRect.width * scale;
      const ch = activeCrop.cropRect.height * scale;

      ctx.save();
      ctx.beginPath();
      ctx.rect(fullTL.x, fullTL.y, fw, fh);
      ctx.rect(cropTL.x, cropTL.y, cw, ch);
      ctx.fillStyle = "rgba(9, 9, 11, 0.55)";
      ctx.fill("evenodd");

      // 三分线参考网
      ctx.strokeStyle = "rgba(255, 255, 255, 0.35)";
      ctx.lineWidth = 1;
      for (let i = 1; i <= 2; i++) {
        ctx.beginPath();
        ctx.moveTo(cropTL.x + (cw * i) / 3, cropTL.y);
        ctx.lineTo(cropTL.x + (cw * i) / 3, cropTL.y + ch);
        ctx.moveTo(cropTL.x, cropTL.y + (ch * i) / 3);
        ctx.lineTo(cropTL.x + cw, cropTL.y + (ch * i) / 3);
        ctx.stroke();
      }

      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = 1.75;
      ctx.strokeRect(cropTL.x, cropTL.y, cw, ch);

      const cHandles = handlePositions({ x: cropTL.x, y: cropTL.y, width: cw, height: ch });
      for (const hp of Object.values(cHandles)) {
        ctx.fillStyle = "#ffffff";
        ctx.strokeStyle = "#3b6ff5";
        ctx.lineWidth = 1.5;
        ctx.beginPath();
        ctx.roundRect(hp.x - 4.5, hp.y - 4.5, 9, 9, 2);
        ctx.fill();
        ctx.stroke();
      }
      ctx.restore();
      return;
    }

    // 选中框与控点（仅在 select 工具且无裁剪/文字编辑时绘制）
    if (tool === "select" && selectedIds.length > 0 && !editor) {
      const selected = curDoc.elements.filter((el) => selectedIds.includes(el.id));
      const allLocked = selected.length > 0 && selected.every((el) => el.locked);

      if (selected.length === 1 && selected[0].kind === "line") {
        // 单选直线/箭头：画所有顶点手柄 + 各段中点新增拐点小柄
        const line = selected[0];
        const { controlPoints } = getLineRenderPoints(line, curDoc.elements);
        const stagePts = controlPoints.map(canvasToStage);
        ctx.save();
        ctx.strokeStyle = allLocked ? "#71717a" : "#3b6ff5";
        ctx.lineWidth = 1;
        ctx.setLineDash([4, 3]);
        ctx.beginPath();
        ctx.moveTo(stagePts[0].x, stagePts[0].y);
        for (let i = 1; i < stagePts.length; i++) ctx.lineTo(stagePts[i].x, stagePts[i].y);
        ctx.stroke();
        ctx.setLineDash([]);

        if (!allLocked) {
          // 中点新增拐点小柄
          for (let i = 0; i < stagePts.length - 1; i++) {
            const mx = (stagePts[i].x + stagePts[i + 1].x) / 2;
            const my = (stagePts[i].y + stagePts[i + 1].y) / 2;
            if (
              Math.hypot(stagePts[i + 1].x - stagePts[i].x, stagePts[i + 1].y - stagePts[i].y) < 36
            ) {
              continue;
            }
            ctx.beginPath();
            ctx.arc(mx, my, 4, 0, Math.PI * 2);
            ctx.fillStyle = "rgba(59, 111, 245, 0.22)";
            ctx.fill();
            ctx.lineWidth = 1.25;
            ctx.strokeStyle = "#3b6ff5";
            ctx.stroke();
          }

          // 各顶点拖拽手柄
          for (let i = 0; i < stagePts.length; i++) {
            const p = stagePts[i];
            const isBound =
              (i === 0 && Boolean(line.startBinding)) ||
              (i === stagePts.length - 1 && Boolean(line.endBinding));
            ctx.beginPath();
            ctx.arc(p.x, p.y, 5.2, 0, Math.PI * 2);
            ctx.fillStyle = isBound ? "#3b6ff5" : "#ffffff";
            ctx.fill();
            ctx.lineWidth = 1.75;
            ctx.strokeStyle = isBound ? "#ffffff" : "#3b6ff5";
            ctx.stroke();
          }
        }
        ctx.restore();
      } else if (selected.length > 0) {
        const single = selected.length === 1 ? selected[0] : null;
        const box = single
          ? getElementLocalBounds(single)
          : unionBounds(selected.map(getElementWorldBounds));
        if (box) {
          const rotation = single?.rotation ?? 0;
          const centerStage = canvasToStage(getBoundsCenter(box));
          const sx = box.width * scale;
          const sy = box.height * scale;

          ctx.save();
          if (clipFixed) {
            // 固定纸张内选框视觉柔和超出一点避免截断手柄，不远溢出舞台
            ctx.beginPath();
            ctx.rect(0, 0, stageSize.width, stageSize.height);
            ctx.clip();
          }
          ctx.translate(centerStage.x, centerStage.y);
          if (rotation) ctx.rotate(rotation);

          ctx.strokeStyle = allLocked ? "#71717a" : "#3b6ff5";
          ctx.lineWidth = 1.25;
          if (allLocked) ctx.setLineDash([4, 3]);
          ctx.strokeRect(-sx / 2, -sy / 2, sx, sy);
          ctx.setLineDash([]);

          if (allLocked) {
            // 锁定态在左上角画简洁小锁标签
            ctx.fillStyle = "#52525b";
            ctx.beginPath();
            ctx.roundRect(-sx / 2, -sy / 2 - 20, 46, 16, 4);
            ctx.fill();
            ctx.fillStyle = "#ffffff";
            ctx.font = "500 10px sans-serif";
            ctx.textAlign = "center";
            ctx.textBaseline = "middle";
            ctx.fillText("Locked", -sx / 2 + 23, -sy / 2 - 12);
          } else {
            // 8 个缩放手柄
            const pts: Point[] = [
              { x: -sx / 2, y: -sy / 2 },
              { x: 0, y: -sy / 2 },
              { x: sx / 2, y: -sy / 2 },
              { x: sx / 2, y: 0 },
              { x: sx / 2, y: sy / 2 },
              { x: 0, y: sy / 2 },
              { x: -sx / 2, y: sy / 2 },
              { x: -sx / 2, y: 0 },
            ];
            for (const hp of pts) {
              ctx.fillStyle = "#ffffff";
              ctx.strokeStyle = "#3b6ff5";
              ctx.lineWidth = 1.5;
              ctx.beginPath();
              ctx.roundRect(hp.x - 4, hp.y - 4, 8, 8, 2);
              ctx.fill();
              ctx.stroke();
            }

            // 单选与多选均支持顶部旋转控点
            ctx.beginPath();
            ctx.moveTo(0, -sy / 2);
            ctx.lineTo(0, -sy / 2 - ROTATE_OFFSET_PX);
            ctx.strokeStyle = "#3b6ff5";
            ctx.lineWidth = 1.25;
            ctx.stroke();

            ctx.beginPath();
            ctx.arc(0, -sy / 2 - ROTATE_OFFSET_PX, 4.5, 0, Math.PI * 2);
            ctx.fillStyle = "#ffffff";
            ctx.fill();
            ctx.stroke();

            // 旋转拖拽中的实时角度提示胶囊
            if (inter?.kind === "rotate") {
              ctx.save();
              ctx.rotate(-rotation);
              const badgeY = -Math.hypot(sx, sy) / 2 - 22;
              const label = `${inter.currentDeg}°`;
              ctx.fillStyle = "rgba(24, 24, 27, 0.9)";
              ctx.beginPath();
              ctx.roundRect(-22, badgeY - 10, 44, 20, 6);
              ctx.fill();
              ctx.fillStyle = "#ffffff";
              ctx.font = "500 11px ui-monospace, monospace";
              ctx.textAlign = "center";
              ctx.textBaseline = "middle";
              ctx.fillText(label, 0, badgeY + 0.5);
              ctx.restore();
            }
          }
          ctx.restore();

          // 单选 Callout 时绘制引线端点拖拽手柄（或引出小柄）
          if (single?.kind === "callout" && !allLocked) {
            const ptrPt = single.pointer
              ? canvasToStage(single.pointer)
              : canvasToStage({ x: single.x + single.radius + 18 / scale, y: single.y });
            ctx.save();
            ctx.beginPath();
            ctx.arc(ptrPt.x, ptrPt.y, 5, 0, Math.PI * 2);
            ctx.fillStyle = single.pointer ? "#3b6ff5" : "#ffffff";
            ctx.fill();
            ctx.strokeStyle = single.pointer ? "#ffffff" : "#3b6ff5";
            ctx.lineWidth = 1.6;
            ctx.stroke();
            ctx.restore();
          }
        }
      }
    }
  }, [
    stageSize,
    tool,
    selectedIds,
    strokeSize,
    spacePressed,
    eyedropperActive,
    eraserMode,
    editor,
    getImage,
    canvasToStage,
  ]);

  const scheduleOverlay = useCallback(() => {
    if (overlayRafRef.current !== null) return;
    overlayRafRef.current = requestAnimationFrame(() => {
      overlayRafRef.current = null;
      paintOverlay();
    });
  }, [paintOverlay]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 文档、裁剪或视口几何变化时同步重绘叠加层
  useEffect(() => {
    paintOverlay();
  }, [paintOverlay, doc, layout, cropSession]);

  useEffect(
    () => () => {
      if (overlayRafRef.current !== null) cancelAnimationFrame(overlayRafRef.current);
    },
    [],
  );

  // 提交当前内联编辑器（四类统一由此提交，防止 Esc / Ctrl+Enter 与 blur 重复触发）
  const commitEditor = useCallback(() => {
    const current = editorRef.current;
    if (!current) return;
    editorRef.current = null;
    setEditor(null);

    const style = textStyleRef.current;
    const base = docRef.current;

    if (current.kind === "standalone") {
      const trimmed = current.value.trimEnd();
      if (current.elementId) {
        if (!trimmed.trim()) {
          onCommitDocument({
            ...base,
            elements: syncBoundArrows(base.elements.filter((el) => el.id !== current.elementId)),
          });
          onChangeSelection([]);
        } else {
          onCommitDocument({
            ...base,
            elements: syncBoundArrows(
              base.elements.map((el) =>
                el.id === current.elementId && el.kind === "text"
                  ? {
                      ...el,
                      text: trimmed,
                      color: style.color,
                      fontSize: style.fontSize,
                      fontFamily: style.fontFamily,
                      align: style.align,
                      pill: style.pill,
                    }
                  : el,
              ),
              new Set([current.elementId]),
            ),
          });
        }
      } else if (trimmed.trim()) {
        const nextEl: TextElement = {
          id: nanoid(),
          kind: "text",
          x: current.x,
          y: current.y,
          text: trimmed,
          color: style.color,
          fontSize: style.fontSize,
          fontFamily: style.fontFamily,
          align: style.align,
          pill: style.pill,
          width: current.width,
          rotation: 0,
          opacity: 1,
        };
        onCommitDocument({ ...base, elements: [...base.elements, nextEl] });
        onChangeSelection([nextEl.id]);
        if (!toolLocked) onAutoSwitchToSelect();
      }
      return;
    }

    if (current.kind === "bound-box") {
      const trimmed = current.value.trimEnd();
      onCommitDocument({
        ...base,
        elements: base.elements.map((el) => {
          if (el.id !== current.elementId || el.kind !== "box") return el;
          if (!trimmed.trim()) return { ...el, boundText: undefined };
          return {
            ...el,
            boundText: {
              text: trimmed,
              color: el.boundText?.color,
              fontSize:
                el.boundText?.fontSize ??
                Math.min(24, Math.max(16, Math.round(style.fontSize * 0.72))),
              fontFamily: el.boundText?.fontFamily ?? style.fontFamily,
              align: el.boundText?.align ?? "center",
            },
          };
        }),
      });
      return;
    }

    if (current.kind === "line-label") {
      const trimmed = current.value.trimEnd();
      onCommitDocument({
        ...base,
        elements: base.elements.map((el) => {
          if (el.id !== current.elementId || el.kind !== "line") return el;
          if (!trimmed.trim()) return { ...el, label: undefined };
          return {
            ...el,
            label: {
              text: trimmed,
              color: el.label?.color,
              fontSize: el.label?.fontSize ?? 16,
              fontFamily: el.label?.fontFamily ?? style.fontFamily,
            },
          };
        }),
      });
      return;
    }

    if (current.kind === "frame-title") {
      const trimmed = current.value.trim();
      onCommitDocument({
        ...base,
        elements: base.elements.map((el) =>
          el.id === current.elementId && el.kind === "frame"
            ? { ...el, title: trimmed || undefined }
            : el,
        ),
      });
      return;
    }

    if (current.kind === "callout-number") {
      const num = Number.parseInt(current.value.trim(), 10);
      if (Number.isFinite(num) && num >= 0 && num <= 999) {
        onCommitDocument({
          ...base,
          elements: base.elements.map((el) =>
            el.id === current.elementId && el.kind === "callout" ? { ...el, number: num } : el,
          ),
        });
      }
    }
  }, [onCommitDocument, onChangeSelection, toolLocked, onAutoSwitchToSelect]);

  // 切换到非文字/选择工具时自动提交编辑器
  useEffect(() => {
    if (tool !== "text" && tool !== "select" && editor) {
      commitEditor();
    }
  }, [tool, editor, commitEditor]);

  // 编辑器实例打开时自动聚焦
  const editorKey = editor
    ? `${editor.kind}:${"elementId" in editor ? (editor.elementId ?? "new") : ""}:${"x" in editor ? `${editor.x}:${editor.y}` : ""}`
    : null;
  useEffect(() => {
    if (!editorKey) return;
    const frame = requestAnimationFrame(() => {
      const ta = textareaRef.current;
      if (!ta) return;
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
    });
    return () => cancelAnimationFrame(frame);
  }, [editorKey]);

  // 检测命中选区控点
  const hitTestControls = useCallback(
    (
      canvasPt: Point,
    ):
      | { kind: "rotate"; activeIds: string[]; center: Point; singleInitialRotation: number | null }
      | { kind: "line-point"; el: LineElement; index: number }
      | { kind: "line-midpoint"; el: LineElement; insertIndex: number; point: Point }
      | { kind: "callout-pointer"; el: CalloutElement }
      | {
          kind: "resize";
          handle: ResizeHandle;
          bounds: Bounds;
          rotation: number;
          center: Point;
          preserveAspect: boolean;
          textWidthOnly: boolean;
        }
      | null => {
      if (tool !== "select" || selectedIds.length === 0) return null;
      const selected = docRef.current.elements.filter((el) => selectedIds.includes(el.id));
      if (selected.length === 0 || selected.every((el) => el.locked)) return null;
      const { scale } = layoutRef.current;
      const tol = HANDLE_HIT_PX / Math.max(0.1, scale);

      if (selected.length === 1 && selected[0].kind === "line") {
        const line = selected[0];
        const { controlPoints } = getLineRenderPoints(line, docRef.current.elements);
        for (let i = 0; i < controlPoints.length; i++) {
          if (Math.hypot(canvasPt.x - controlPoints[i].x, canvasPt.y - controlPoints[i].y) <= tol) {
            return { kind: "line-point", el: line, index: i };
          }
        }
        for (let i = 0; i < controlPoints.length - 1; i++) {
          const mx = (controlPoints[i].x + controlPoints[i + 1].x) / 2;
          const my = (controlPoints[i].y + controlPoints[i + 1].y) / 2;
          if (Math.hypot(canvasPt.x - mx, canvasPt.y - my) <= tol * 0.9) {
            return { kind: "line-midpoint", el: line, insertIndex: i + 1, point: { x: mx, y: my } };
          }
        }
        return null;
      }

      const single = selected.length === 1 ? selected[0] : null;
      if (single?.kind === "callout") {
        const ptrHandle = single.pointer ?? {
          x: single.x + single.radius + 18 / Math.max(0.1, scale),
          y: single.y,
        };
        if (Math.hypot(canvasPt.x - ptrHandle.x, canvasPt.y - ptrHandle.y) <= tol * 1.1) {
          return { kind: "callout-pointer", el: single };
        }
      }

      const bounds = single
        ? getElementLocalBounds(single)
        : unionBounds(selected.map(getElementWorldBounds));
      if (!bounds) return null;

      const rotation = single?.rotation ?? 0;
      const center = getBoundsCenter(bounds);
      const localPt = rotation ? rotatePoint(canvasPt, center, -rotation) : canvasPt;

      const rotHandle = {
        x: bounds.x + bounds.width / 2,
        y: bounds.y - ROTATE_OFFSET_PX / Math.max(0.1, scale),
      };
      if (Math.hypot(localPt.x - rotHandle.x, localPt.y - rotHandle.y) <= tol * 1.15) {
        return {
          kind: "rotate",
          activeIds: selected.filter((el) => !el.locked).map((el) => el.id),
          center,
          singleInitialRotation: single ? single.rotation : null,
        };
      }

      const handles = handlePositions(bounds);
      for (const [handle, hp] of Object.entries(handles) as [ResizeHandle, Point][]) {
        if (Math.hypot(localPt.x - hp.x, localPt.y - hp.y) <= tol) {
          const textWidthOnly = Boolean(
            single?.kind === "text" && (handle === "e" || handle === "w"),
          );
          const preserveAspect = Boolean(
            single &&
              !textWidthOnly &&
              (single.kind === "image" || single.kind === "callout" || single.kind === "text"),
          );
          return {
            kind: "resize",
            handle,
            bounds,
            rotation,
            center,
            preserveAspect,
            textWidthOnly,
          };
        }
      }
      return null;
    },
    [tool, selectedIds],
  );

  // 从顶到底查找全部命中的元素（用于精准选择与 Alt+点击循环穿透）
  const findAllHitElements = useCallback(
    (canvasPt: Point, allowHollowInterior = false): SketchElement[] => {
      const tol = 11 / Math.max(0.15, layoutRef.current.scale);
      const list = docRef.current.elements;
      const hits: SketchElement[] = [];
      for (let i = list.length - 1; i >= 0; i--) {
        if (
          hitTestElement(list[i], canvasPt, tol, {
            allowHollowInterior,
            elements: list,
          })
        ) {
          hits.push(list[i]);
        }
      }
      return hits;
    },
    [],
  );

  const findHitElement = useCallback(
    (canvasPt: Point, allowHollowInterior = false): SketchElement | null => {
      return findAllHitElements(canvasPt, allowHollowInterior)[0] ?? null;
    },
    [findAllHitElements],
  );

  // 从静态画布读取像素颜色（吸管工具 I）
  const sampleEyedropperAt = useCallback((clientX: number, clientY: number): string | null => {
    const canvas = staticCanvasRef.current;
    const stage = stageRef.current;
    if (!canvas || !stage) return null;
    const rect = stage.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    const px = Math.max(0, Math.min(canvas.width - 1, Math.round((clientX - rect.left) * dpr)));
    const py = Math.max(0, Math.min(canvas.height - 1, Math.round((clientY - rect.top) * dpr)));
    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) return null;
    const data = ctx.getImageData(px, py, 1, 1).data;
    if (data[3] === 0) return resolveCanvasBgHex(docRef.current, hostDarkRef.current);
    return rgbToHex(data[0], data[1], data[2]);
  }, []);

  const handlePointerDown = (event: PointerEvent<HTMLCanvasElement>) => {
    // 右键记录命中目标供上下文菜单使用
    if (event.button === 2) {
      const pt = clientToCanvas(event.clientX, event.clientY);
      const hit = findHitElement(pt, true);
      onContextTarget?.(pt, hit?.id ?? null);
      return;
    }

    // 吸管模式：左键点击直接取色
    if (eyedropperActive && event.button === 0) {
      event.preventDefault();
      const sampled = sampleEyedropperAt(event.clientX, event.clientY);
      if (sampled) onPickEyedropperColor(sampled);
      return;
    }

    // 裁剪模式
    if (cropRef.current && event.button === 0) {
      event.preventDefault();
      const pt = clientToCanvas(event.clientX, event.clientY);
      const crop = cropRef.current;
      const tol = HANDLE_HIT_PX / Math.max(0.1, layoutRef.current.scale);
      const handles = handlePositions(crop.cropRect);
      for (const [h, hp] of Object.entries(handles) as [ResizeHandle, Point][]) {
        if (Math.hypot(pt.x - hp.x, pt.y - hp.y) <= tol * 1.2) {
          event.currentTarget.setPointerCapture(event.pointerId);
          interactionRef.current = {
            kind: "crop-drag",
            pointerId: event.pointerId,
            mode: h,
            start: pt,
            initialRect: { ...crop.cropRect },
          };
          return;
        }
      }
      if (pointInBounds(pt, crop.cropRect)) {
        event.currentTarget.setPointerCapture(event.pointerId);
        interactionRef.current = {
          kind: "crop-drag",
          pointerId: event.pointerId,
          mode: "move",
          start: pt,
          initialRect: { ...crop.cropRect },
        };
        return;
      }
      applyCropSession();
      return;
    }

    if (editorRef.current) {
      commitEditor();
      return;
    }

    const isPan = spacePressed || event.button === 1 || (tool === "hand" && event.button === 0);
    if (isPan) {
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      interactionRef.current = {
        kind: "pan",
        pointerId: event.pointerId,
        lastX: event.clientX,
        lastY: event.clientY,
      };
      setCursorStyle("grabbing");
      return;
    }

    if (event.button !== 0) return;
    event.preventDefault();
    const rawPt = clientToCanvas(event.clientX, event.clientY);
    const pt =
      snapGrid && !event.ctrlKey && tool !== "brush" && tool !== "eraser" && tool !== "select"
        ? snapPointToGrid(rawPt)
        : rawPt;

    // 正在连续单击绘制多段折线
    if (polylineRef.current && (tool === "arrow" || tool === "line")) {
      const poly = polylineRef.current;
      const prevPts = getLinePoints(poly.element);
      const last = prevPts[prevPts.length - 1];
      const nextPt = event.shiftKey ? constrainLineEnd(last, pt) : pt;
      const cand =
        arrowBinding && !event.ctrlKey
          ? findBindingTarget(nextPt, docRef.current.elements, poly.element.id, 18, last)
          : null;
      const finalPt = cand ? cand.snapPoint : nextPt;
      const updated = withLinePoints(
        {
          ...poly.element,
          endBinding: cand ? cand.binding : null,
        },
        [...prevPts, finalPt],
      );
      polylineRef.current = { element: updated, previewPoint: finalPt };
      // 若连续点击吸附到目标图形，自动结束折线连线
      if (cand) {
        finishPolylineBuild(true);
      }
      scheduleOverlay();
      return;
    }

    // 油漆桶填充（Bucket Fill B）
    if (tool === "fill") {
      const fillHex = fillColor !== "transparent" ? fillColor : color;
      const hit = findHitElement(rawPt, true);
      if (hit && !hit.locked && hit.kind === "box") {
        const nextFillMode: FillMode = fillMode === "none" ? "solid" : fillMode;
        onCommitDocument({
          ...docRef.current,
          elements: docRef.current.elements.map((el) =>
            el.id === hit.id && el.kind === "box"
              ? { ...el, tone: undefined, fillColor: fillHex, fillMode: nextFillMode }
              : el,
          ),
        });
        return;
      }
      if (hit && !hit.locked && hit.kind === "frame") {
        onCommitDocument({
          ...docRef.current,
          elements: docRef.current.elements.map((el) =>
            el.id === hit.id && el.kind === "frame"
              ? { ...el, tone: undefined, fillColor: fillHex }
              : el,
          ),
        });
        return;
      }
      if (hit && !hit.locked && hit.kind === "stroke") {
        onCommitDocument({
          ...docRef.current,
          elements: docRef.current.elements.map((el) =>
            el.id === hit.id && el.kind === "stroke"
              ? { ...el, fillColor: fillHex, fillMode: fillMode === "none" ? "solid" : fillMode }
              : el,
          ),
        });
        return;
      }
      if (!hit && fillHex !== "transparent") {
        onCommitDocument({
          ...docRef.current,
          background: colorLuminance(fillHex) < 0.35 ? "dark" : "white",
          backgroundColor: fillHex,
        });
      }
      return;
    }

    // 画笔 / 荧光笔 / Draw to Shape
    if (tool === "brush" || tool === "draw2shape") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const isHighlighter = tool === "brush" && brushKind === "highlighter";
      const pressure = event.pointerType === "pen" ? Math.max(0.05, event.pressure) : 0.5;
      const el: FreehandElement = {
        id: nanoid(),
        kind: "stroke",
        brush: isHighlighter ? "highlighter" : "pen",
        color,
        size: strokeSize,
        opacity: isHighlighter ? Math.min(opacity, 0.36) : opacity,
        rotation: 0,
        points: [[rawPt.x, rawPt.y, pressure]],
      };
      interactionRef.current = {
        kind: "stroke",
        pointerId: event.pointerId,
        element: el,
        startPoint: rawPt,
        draw2shape: tool === "draw2shape",
      };
      scheduleOverlay();
      return;
    }

    // 矩形 / 椭圆 / 菱形 / 数据库圆柱 / 分组框 / 打码 / 聚光灯
    if (
      tool === "rect" ||
      tool === "ellipse" ||
      tool === "diamond" ||
      tool === "cylinder" ||
      tool === "frame" ||
      tool === "redact" ||
      tool === "spotlight"
    ) {
      event.currentTarget.setPointerCapture(event.pointerId);
      const id = nanoid();
      let el: BoxShapeElement | FrameElement | RedactElement | SpotlightElement;
      if (tool === "redact") {
        el = {
          id,
          kind: "redact",
          x: pt.x,
          y: pt.y,
          width: 0,
          height: 0,
          mode: redactMode,
          intensity: redactIntensity,
          rotation: 0,
          opacity: 1,
        };
      } else if (tool === "spotlight") {
        el = {
          id,
          kind: "spotlight",
          shape: spotlightShape,
          x: pt.x,
          y: pt.y,
          width: 0,
          height: 0,
          dimOpacity: spotlightDim,
          cornerStyle,
          rotation: 0,
          opacity: 1,
        };
      } else if (tool === "frame") {
        el = {
          id,
          kind: "frame",
          x: pt.x,
          y: pt.y,
          width: 0,
          height: 0,
          title: "Group",
          color,
          fillColor: fillColor !== "transparent" ? fillColor : undefined,
          strokeWidth: Math.min(strokeSize, 2),
          strokeStyle: "dashed",
          cornerStyle,
          rotation: 0,
          opacity,
          seed: hashElementSeed(id),
        };
      } else {
        const effFillMode: FillMode =
          fillColor !== "transparent" && fillMode === "none" ? "solid" : fillMode;
        el = {
          id,
          kind: "box",
          shape: tool,
          x: pt.x,
          y: pt.y,
          width: 0,
          height: 0,
          color,
          fillColor: fillColor !== "transparent" ? fillColor : undefined,
          strokeWidth: strokeSize,
          fillMode: effFillMode,
          strokeStyle,
          cornerStyle,
          rotation: 0,
          opacity,
          seed: hashElementSeed(id),
        };
      }
      interactionRef.current = {
        kind: "box",
        pointerId: event.pointerId,
        start: pt,
        element: el,
      };
      scheduleOverlay();
      return;
    }

    // 箭头 / 直线（支持起始端吸附绑定）
    if (tool === "arrow" || tool === "line") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const startCand =
        arrowBinding && !event.ctrlKey
          ? findBindingTarget(pt, docRef.current.elements, null, 18)
          : null;
      const startPt = startCand ? startCand.snapPoint : pt;
      const el = withLinePoints(
        {
          id: nanoid(),
          kind: "line",
          shape: tool,
          x1: startPt.x,
          y1: startPt.y,
          x2: startPt.x,
          y2: startPt.y,
          arrowType,
          startArrowhead: tool === "arrow" ? startArrowhead : "none",
          endArrowhead: tool === "arrow" ? endArrowhead : "none",
          startBinding: startCand ? startCand.binding : null,
          endBinding: null,
          color,
          strokeWidth: strokeSize,
          strokeStyle,
          rotation: 0,
          opacity,
        },
        [startPt, startPt],
      );
      bindingHighlightRef.current = startCand;
      interactionRef.current = {
        kind: "line",
        pointerId: event.pointerId,
        start: startPt,
        element: el,
        dragging: false,
      };
      scheduleOverlay();
      return;
    }

    // 序号圆标（轻点放圆标，拖拽直接拉出引线箭头）
    if (tool === "callout") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const radius = Math.max(16, Math.min(44, 13 + strokeSize * 1.35));
      const callout: CalloutElement = {
        id: nanoid(),
        kind: "callout",
        x: pt.x,
        y: pt.y,
        radius,
        number: nextCalloutNumber(docRef.current.elements),
        color,
        pointer: null,
        rotation: 0,
        opacity,
      };
      interactionRef.current = {
        kind: "callout",
        pointerId: event.pointerId,
        element: callout,
      };
      scheduleOverlay();
      return;
    }

    // 文字工具
    if (tool === "text") {
      const hit = findHitElement(rawPt, true);
      if (
        hit &&
        !hit.locked &&
        (hit.kind === "text" || hit.kind === "box" || hit.kind === "line")
      ) {
        openEditorForElement(hit);
      } else {
        setEditor({
          kind: "standalone",
          elementId: null,
          x: pt.x,
          y: pt.y,
          value: "",
        });
      }
      return;
    }

    // 橡皮擦（支持整对象擦除与手绘笔迹局部切分擦除）
    if (tool === "eraser") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const radius = Math.max(8, strokeSize * 0.9);
      if (eraserMode === "partial") {
        beforeDragDocRef.current = docRef.current;
        const nextElements: SketchElement[] = [];
        let changed = false;
        const erasedObjects = new Set<string>();
        for (const el of docRef.current.elements) {
          if (el.locked) {
            nextElements.push(el);
            continue;
          }
          if (el.kind === "stroke") {
            const split = splitStrokeByEraser(el, rawPt, rawPt, radius);
            if (split.length !== 1 || split[0] !== el) changed = true;
            nextElements.push(...split);
          } else {
            if (segmentHitsElement(el, rawPt, rawPt, radius, docRef.current.elements)) {
              erasedObjects.add(el.id);
            }
            nextElements.push(el);
          }
        }
        if (changed) onPreviewDocument({ ...docRef.current, elements: nextElements });
        if (erasedObjects.size > 0) setErasingIds(new Set(erasedObjects));
        interactionRef.current = {
          kind: "erase-partial",
          pointerId: event.pointerId,
          lastPoint: rawPt,
          trail: [rawPt],
          changed,
          erasedObjectIds: erasedObjects,
        };
      } else {
        const hitSet = new Set<string>();
        for (const el of docRef.current.elements) {
          if (el.locked) continue;
          if (segmentHitsElement(el, rawPt, rawPt, radius, docRef.current.elements)) {
            hitSet.add(el.id);
          }
        }
        interactionRef.current = {
          kind: "erase-object",
          pointerId: event.pointerId,
          lastPoint: rawPt,
          trail: [rawPt],
          erasedIds: hitSet,
        };
        if (hitSet.size > 0) setErasingIds(new Set(hitSet));
      }
      scheduleOverlay();
      return;
    }

    // ==================== Select 选择工具 ====================
    const ctrl = hitTestControls(rawPt);
    if (ctrl) {
      event.currentTarget.setPointerCapture(event.pointerId);
      beforeDragDocRef.current = docRef.current;
      if (ctrl.kind === "line-point") {
        interactionRef.current = {
          kind: "line-point",
          pointerId: event.pointerId,
          elementId: ctrl.el.id,
          pointIndex: ctrl.index,
          baseElements: docRef.current.elements,
          changed: false,
        };
      } else if (ctrl.kind === "line-midpoint") {
        // 先记录待插入中点，只有拖动超过阈值才插入新拐点，确保双击箭头正中时正常打开线上标签编辑器
        interactionRef.current = {
          kind: "line-midpoint-pending",
          pointerId: event.pointerId,
          elementId: ctrl.el.id,
          insertIndex: ctrl.insertIndex,
          point: ctrl.point,
          startRaw: rawPt,
          baseElements: docRef.current.elements,
        };
      } else if (ctrl.kind === "callout-pointer") {
        interactionRef.current = {
          kind: "callout-pointer",
          pointerId: event.pointerId,
          elementId: ctrl.el.id,
          baseElements: docRef.current.elements,
          changed: false,
        };
      } else if (ctrl.kind === "rotate") {
        interactionRef.current = {
          kind: "rotate",
          pointerId: event.pointerId,
          activeIds: ctrl.activeIds,
          center: ctrl.center,
          startPointerAngle: Math.atan2(rawPt.y - ctrl.center.y, rawPt.x - ctrl.center.x),
          baseElements: docRef.current.elements,
          singleInitialRotation: ctrl.singleInitialRotation,
          currentDeg: Math.round((((ctrl.singleInitialRotation ?? 0) * 180) / Math.PI + 360) % 360),
          changed: false,
        };
      } else {
        const movableIds = docRef.current.elements
          .filter((el) => selectedIds.includes(el.id) && !el.locked)
          .map((el) => el.id);
        interactionRef.current = {
          kind: "resize",
          pointerId: event.pointerId,
          handle: ctrl.handle,
          initialBounds: ctrl.bounds,
          rotation: ctrl.rotation,
          center: ctrl.center,
          baseElements: docRef.current.elements,
          activeIds: movableIds,
          preserveAspect: ctrl.preserveAspect,
          textWidthOnly: ctrl.textWidthOnly,
          changed: false,
        };
      }
      return;
    }

    // 检查是否点击在「已选中选区的包围盒内部」——彻底修复空心矩形选中后拖不动的问题！
    const currentSelectedEls = docRef.current.elements.filter((el) => selectedIds.includes(el.id));
    const currentSelBounds = unionBounds(currentSelectedEls.map(getElementWorldBounds));
    const hitsNormal = findAllHitElements(rawPt, false);
    const topNormalHit = hitsNormal[0] ?? null;

    if (
      !event.shiftKey &&
      !event.altKey &&
      !event.ctrlKey &&
      currentSelectedEls.length > 0 &&
      currentSelBounds &&
      pointInBounds(rawPt, currentSelBounds, 2) &&
      (!topNormalHit || selectedIds.includes(topNormalHit.id))
    ) {
      const movableIds = currentSelectedEls.filter((el) => !el.locked).map((el) => el.id);
      if (movableIds.length === 0) return;
      event.currentTarget.setPointerCapture(event.pointerId);
      beforeDragDocRef.current = docRef.current;
      interactionRef.current = {
        kind: "move",
        pointerId: event.pointerId,
        start: rawPt,
        baseElements: docRef.current.elements,
        activeIds: movableIds,
        initialBounds: currentSelBounds,
        moved: false,
      };
      return;
    }

    // 常规命中测试（先精确命中；Alt+点击循环穿透重叠元素；Shift+点击容错命中空心矩形内部）
    let hit: SketchElement | null = topNormalHit;
    if (!hit && event.shiftKey) {
      hit = findHitElement(rawPt, true);
    }
    if (event.altKey && !event.shiftKey) {
      const deepHits = findAllHitElements(rawPt, true);
      if (deepHits.length > 1) {
        const sameSpot =
          Math.hypot(rawPt.x - altCycleRef.current.pt.x, rawPt.y - altCycleRef.current.pt.y) < 10;
        const nextIdx = sameSpot ? (altCycleRef.current.index + 1) % deepHits.length : 0;
        altCycleRef.current = { pt: rawPt, index: nextIdx };
        hit = deepHits[nextIdx];
      } else if (deepHits.length === 1) {
        hit = deepHits[0];
      }
    }

    if (hit) {
      event.currentTarget.setPointerCapture(event.pointerId);
      const hitUnit = event.ctrlKey
        ? [hit.id]
        : expandSelectionWithGroups(docRef.current.elements, [hit.id]);

      let nextSelection = selectedIds;
      if (event.shiftKey) {
        const allIn = hitUnit.every((id) => selectedIds.includes(id));
        nextSelection = allIn
          ? selectedIds.filter((id) => !hitUnit.includes(id))
          : [...new Set([...selectedIds, ...hitUnit])];
        onChangeSelection(nextSelection);
      } else if (!selectedIds.includes(hit.id)) {
        nextSelection = hitUnit;
        onChangeSelection(nextSelection);
      }

      const selectedMovables = docRef.current.elements.filter(
        (el) => nextSelection.includes(el.id) && !el.locked,
      );
      if (selectedMovables.length === 0) return;

      // Alt + 拖拽：原地克隆选中元素并拖动副本
      let baseElements = docRef.current.elements;
      let moveIds = selectedMovables.map((el) => el.id);
      beforeDragDocRef.current = docRef.current;

      if (event.altKey && moveIds.length > 0 && !event.shiftKey) {
        // 仅当真正拖动一定距离时算复制，但为保持即时反馈与旧逻辑一致：若点中的已是当前选区才 Alt 克隆，否则 Alt 轻点穿透优先
        if (selectedIds.includes(hit.id)) {
          const idMap = new Map<string, string>();
          const clones: SketchElement[] = [];
          const cloneIds: string[] = [];
          for (const el of baseElements) {
            if (!moveIds.includes(el.id)) continue;
            const id = nanoid();
            idMap.set(el.id, id);
            cloneIds.push(id);
            clones.push(
              el.kind === "stroke"
                ? { ...el, id, points: el.points.map((p) => [p[0], p[1], p[2]] as StrokePoint) }
                : { ...el, id },
            );
          }
          baseElements = [...baseElements, ...clones];
          moveIds = cloneIds;
          onChangeSelection(cloneIds);
          onPreviewDocument({ ...docRef.current, elements: baseElements });
        }
      }

      const initBounds = unionBounds(
        baseElements.filter((el) => moveIds.includes(el.id)).map(getElementWorldBounds),
      ) ?? { x: rawPt.x, y: rawPt.y, width: 1, height: 1 };

      interactionRef.current = {
        kind: "move",
        pointerId: event.pointerId,
        start: rawPt,
        baseElements,
        activeIds: moveIds,
        initialBounds: initBounds,
        moved: false,
      };
      return;
    }

    // 空白处框选
    event.currentTarget.setPointerCapture(event.pointerId);
    if (!event.shiftKey && selectedIds.length > 0) {
      onChangeSelection([]);
    }
    interactionRef.current = {
      kind: "marquee",
      pointerId: event.pointerId,
      start: rawPt,
      current: rawPt,
      additive: event.shiftKey,
      deepSelect: event.ctrlKey,
      initialSelection: event.shiftKey ? selectedIds : [],
    };
    scheduleOverlay();
  };

  const handlePointerMove = (event: PointerEvent<HTMLCanvasElement>) => {
    const rawPt = clientToCanvas(event.clientX, event.clientY);
    hoverPointRef.current = rawPt;
    const inter = interactionRef.current;

    // 连续单击折线预览跟随鼠标
    if (!inter && polylineRef.current) {
      const pts = getLinePoints(polylineRef.current.element);
      const last = pts[pts.length - 1];
      const nextPt = event.shiftKey ? constrainLineEnd(last, rawPt) : rawPt;
      const cand =
        arrowBinding && !event.ctrlKey
          ? findBindingTarget(
              nextPt,
              docRef.current.elements,
              polylineRef.current.element.id,
              18,
              last,
            )
          : null;
      bindingHighlightRef.current = cand;
      polylineRef.current = {
        ...polylineRef.current,
        previewPoint: cand ? cand.snapPoint : nextPt,
      };
      scheduleOverlay();
      return;
    }

    if (!inter) {
      if (eyedropperActive) {
        setCursorStyle("crosshair");
      } else if (cropRef.current) {
        const tol = HANDLE_HIT_PX / Math.max(0.1, layoutRef.current.scale);
        const handles = handlePositions(cropRef.current.cropRect);
        let found: string | null = null;
        for (const [h, hp] of Object.entries(handles) as [ResizeHandle, Point][]) {
          if (Math.hypot(rawPt.x - hp.x, rawPt.y - hp.y) <= tol * 1.2) {
            const map: Record<ResizeHandle, string> = {
              nw: "nwse-resize",
              se: "nwse-resize",
              ne: "nesw-resize",
              sw: "nesw-resize",
              n: "ns-resize",
              s: "ns-resize",
              e: "ew-resize",
              w: "ew-resize",
            };
            found = map[h];
            break;
          }
        }
        setCursorStyle(
          found ?? (pointInBounds(rawPt, cropRef.current.cropRect) ? "move" : "default"),
        );
      } else if (spacePressed || tool === "hand") {
        setCursorStyle("grab");
      } else if (tool === "select") {
        const ctrl = hitTestControls(rawPt);
        if (ctrl?.kind === "rotate") setCursorStyle("grab");
        else if (
          ctrl?.kind === "line-point" ||
          ctrl?.kind === "line-midpoint" ||
          ctrl?.kind === "callout-pointer"
        ) {
          setCursorStyle("move");
        } else if (ctrl?.kind === "resize") {
          const map: Record<ResizeHandle, string> = {
            nw: "nwse-resize",
            se: "nwse-resize",
            ne: "nesw-resize",
            sw: "nesw-resize",
            n: "ns-resize",
            s: "ns-resize",
            e: "ew-resize",
            w: "ew-resize",
          };
          setCursorStyle(map[ctrl.handle]);
        } else {
          const selectedEls = docRef.current.elements.filter((el) => selectedIds.includes(el.id));
          const selBounds = unionBounds(selectedEls.map(getElementWorldBounds));
          const inSel = selBounds ? pointInBounds(rawPt, selBounds, 2) : false;
          setCursorStyle(inSel || findHitElement(rawPt, false) ? "move" : "default");
        }
      } else if (tool === "text") {
        setCursorStyle("text");
      } else if (tool === "eraser") {
        setCursorStyle("none");
        scheduleOverlay();
      } else {
        setCursorStyle("crosshair");
      }
      return;
    }

    if (inter.pointerId !== event.pointerId) return;

    switch (inter.kind) {
      case "pan": {
        const dx = event.clientX - inter.lastX;
        const dy = event.clientY - inter.lastY;
        inter.lastX = event.clientX;
        inter.lastY = event.clientY;
        onChangeView((prev) => ({ ...prev, panX: prev.panX + dx, panY: prev.panY + dy }));
        return;
      }
      case "crop-drag": {
        const cur = cropRef.current;
        if (!cur) return;
        const full = cur.fullBounds;
        if (inter.mode === "move") {
          const dx = rawPt.x - inter.start.x;
          const dy = rawPt.y - inter.start.y;
          const nx = Math.max(
            full.x,
            Math.min(full.x + full.width - inter.initialRect.width, inter.initialRect.x + dx),
          );
          const ny = Math.max(
            full.y,
            Math.min(full.y + full.height - inter.initialRect.height, inter.initialRect.y + dy),
          );
          setCropSession({
            ...cur,
            cropRect: {
              x: nx,
              y: ny,
              width: inter.initialRect.width,
              height: inter.initialRect.height,
            },
          });
        } else {
          const clampedPt = {
            x: Math.max(full.x, Math.min(full.x + full.width, rawPt.x)),
            y: Math.max(full.y, Math.min(full.y + full.height, rawPt.y)),
          };
          const nextRect = resizeBoundsByHandle(
            inter.initialRect,
            inter.mode,
            clampedPt,
            event.shiftKey,
            false,
          );
          setCropSession({ ...cur, cropRect: nextRect });
        }
        return;
      }
      case "stroke": {
        const pressure = event.pointerType === "pen" ? Math.max(0.05, event.pressure) : 0.5;
        if (event.shiftKey && !inter.draw2shape) {
          const end = constrainLineEnd(inter.startPoint, rawPt);
          inter.element = {
            ...inter.element,
            points: [
              [inter.startPoint.x, inter.startPoint.y, pressure],
              [end.x, end.y, pressure],
            ],
          };
        } else {
          const prev = inter.element.points[inter.element.points.length - 1];
          const minStep = 1.5 / Math.max(0.25, layoutRef.current.scale);
          if (!prev || Math.hypot(rawPt.x - prev[0], rawPt.y - prev[1]) >= minStep) {
            inter.element.points.push([rawPt.x, rawPt.y, pressure]);
          }
        }
        scheduleOverlay();
        return;
      }
      case "box": {
        const pt = snapGrid && !event.ctrlKey ? snapPointToGrid(rawPt) : rawPt;
        let dx = pt.x - inter.start.x;
        let dy = pt.y - inter.start.y;
        if (event.shiftKey) {
          const side = Math.max(Math.abs(dx), Math.abs(dy));
          dx = Math.sign(dx || 1) * side;
          dy = Math.sign(dy || 1) * side;
        }
        const x = event.altKey
          ? inter.start.x - Math.abs(dx)
          : Math.min(inter.start.x, inter.start.x + dx);
        const y = event.altKey
          ? inter.start.y - Math.abs(dy)
          : Math.min(inter.start.y, inter.start.y + dy);
        const width = event.altKey ? Math.abs(dx) * 2 : Math.abs(dx);
        const height = event.altKey ? Math.abs(dy) * 2 : Math.abs(dy);
        inter.element = { ...inter.element, x, y, width, height };
        scheduleOverlay();
        return;
      }
      case "line": {
        const pt = snapGrid && !event.ctrlKey ? snapPointToGrid(rawPt) : rawPt;
        if (Math.hypot(pt.x - inter.start.x, pt.y - inter.start.y) > 6) {
          inter.dragging = true;
        }
        const constrained = event.shiftKey ? constrainLineEnd(inter.start, pt) : pt;
        const endCand =
          arrowBinding && !event.ctrlKey
            ? findBindingTarget(
                constrained,
                docRef.current.elements,
                inter.element.id,
                18,
                inter.start,
              )
            : null;
        bindingHighlightRef.current = endCand;
        const endPt = endCand ? endCand.snapPoint : constrained;
        inter.element = withLinePoints(
          { ...inter.element, endBinding: endCand ? endCand.binding : null },
          [inter.start, endPt],
        );
        scheduleOverlay();
        return;
      }
      case "callout": {
        const dist = Math.hypot(rawPt.x - inter.element.x, rawPt.y - inter.element.y);
        inter.element = {
          ...inter.element,
          pointer: dist > inter.element.radius + 10 ? rawPt : null,
        };
        scheduleOverlay();
        return;
      }
      case "erase-object": {
        const radius = Math.max(8, strokeSize * 0.9);
        let added = false;
        for (const el of docRef.current.elements) {
          if (el.locked || inter.erasedIds.has(el.id)) continue;
          if (segmentHitsElement(el, inter.lastPoint, rawPt, radius, docRef.current.elements)) {
            inter.erasedIds.add(el.id);
            added = true;
          }
        }
        inter.lastPoint = rawPt;
        inter.trail.push(rawPt);
        if (inter.trail.length > 24) inter.trail.shift();
        if (added) setErasingIds(new Set(inter.erasedIds));
        scheduleOverlay();
        return;
      }
      case "erase-partial": {
        const radius = Math.max(8, strokeSize * 0.9);
        const nextElements: SketchElement[] = [];
        let splitChanged = false;
        let objAdded = false;
        for (const el of docRef.current.elements) {
          if (el.locked) {
            nextElements.push(el);
            continue;
          }
          if (el.kind === "stroke") {
            const split = splitStrokeByEraser(el, inter.lastPoint, rawPt, radius);
            if (split.length !== 1 || split[0] !== el) {
              splitChanged = true;
              inter.changed = true;
            }
            nextElements.push(...split);
          } else {
            if (
              !inter.erasedObjectIds.has(el.id) &&
              segmentHitsElement(el, inter.lastPoint, rawPt, radius, docRef.current.elements)
            ) {
              inter.erasedObjectIds.add(el.id);
              objAdded = true;
            }
            nextElements.push(el);
          }
        }
        inter.lastPoint = rawPt;
        inter.trail.push(rawPt);
        if (inter.trail.length > 24) inter.trail.shift();
        if (splitChanged) onPreviewDocument({ ...docRef.current, elements: nextElements });
        if (objAdded) setErasingIds(new Set(inter.erasedObjectIds));
        scheduleOverlay();
        return;
      }
      case "move": {
        let dx = rawPt.x - inter.start.x;
        let dy = rawPt.y - inter.start.y;
        if (event.shiftKey) {
          if (Math.abs(dx) >= Math.abs(dy)) dy = 0;
          else dx = 0;
        }
        const activeSet = new Set(inter.activeIds);
        const others = inter.baseElements.filter((el) => !activeSet.has(el.id));
        const tentativeBounds: Bounds = {
          x: inter.initialBounds.x + dx,
          y: inter.initialBounds.y + dy,
          width: inter.initialBounds.width,
          height: inter.initialBounds.height,
        };
        const snapEnabled = (snapObjects || snapGrid) && !event.ctrlKey;
        if (snapEnabled) {
          const snap = computeMoveSnap(tentativeBounds, others, {
            snapObjects,
            snapGrid,
            threshold: 7 / Math.max(0.25, layoutRef.current.scale),
          });
          dx += snap.dx;
          dy += snap.dy;
          snapGuidesRef.current = snap.guides;
        } else {
          snapGuidesRef.current = [];
        }

        if (Math.hypot(dx, dy) > 0.5) inter.moved = true;
        const moved = inter.baseElements.map((el) =>
          activeSet.has(el.id) ? translateElement(el, dx, dy) : el,
        );
        const synced = syncBoundArrows(moved, activeSet);
        onPreviewDocument({ ...docRef.current, elements: synced });
        scheduleOverlay();
        return;
      }
      case "resize": {
        const pt = snapGrid && !event.ctrlKey ? snapPointToGrid(rawPt) : rawPt;
        const localPt = inter.rotation ? rotatePoint(pt, inter.center, -inter.rotation) : pt;
        const keepAspect = inter.textWidthOnly ? false : inter.preserveAspect !== event.shiftKey;
        const nextBounds = resizeBoundsByHandle(
          inter.initialBounds,
          inter.handle,
          localPt,
          keepAspect,
          event.altKey,
        );
        inter.changed = true;
        const activeSet = new Set(inter.activeIds);
        const resized = inter.baseElements.map((el) =>
          activeSet.has(el.id)
            ? resizeElementInBounds(el, inter.initialBounds, nextBounds, {
                resizeTextWrapWidthOnly: inter.textWidthOnly,
              })
            : el,
        );
        const synced = syncBoundArrows(resized, activeSet);
        onPreviewDocument({ ...docRef.current, elements: synced });
        return;
      }
      case "rotate": {
        const curAngle = Math.atan2(rawPt.y - inter.center.y, rawPt.x - inter.center.x);
        let delta = curAngle - inter.startPointerAngle;
        if (event.shiftKey) {
          if (inter.singleInitialRotation !== null) {
            const target = snapAngle(inter.singleInitialRotation + delta, Math.PI / 12);
            delta = target - inter.singleInitialRotation;
          } else {
            delta = snapAngle(delta, Math.PI / 12);
          }
        }
        const dispAngle = (inter.singleInitialRotation ?? 0) + delta;
        inter.currentDeg = Math.round(((((dispAngle * 180) / Math.PI) % 360) + 360) % 360);
        inter.changed = true;

        const activeSet = new Set(inter.activeIds);
        const rotated = inter.baseElements.map((el) => {
          if (!activeSet.has(el.id)) return el;
          if (inter.singleInitialRotation !== null && inter.activeIds.length === 1) {
            return { ...el, rotation: inter.singleInitialRotation + delta };
          }
          return rotateElementAround(el, inter.center, delta);
        });
        const synced = syncBoundArrows(rotated, activeSet);
        onPreviewDocument({ ...docRef.current, elements: synced });
        scheduleOverlay();
        return;
      }
      case "line-midpoint-pending": {
        const dragDist = Math.hypot(rawPt.x - inter.startRaw.x, rawPt.y - inter.startRaw.y);
        if (dragDist < 4 / Math.max(0.25, layoutRef.current.scale)) return;
        const targetEl = inter.baseElements.find(
          (el): el is LineElement => el.id === inter.elementId && el.kind === "line",
        );
        if (!targetEl) return;
        const pts = [...getLinePoints(targetEl)];
        pts.splice(inter.insertIndex, 0, rawPt);
        const inserted = inter.baseElements.map((el) =>
          el.id === inter.elementId && el.kind === "line" ? withLinePoints(el, pts) : el,
        );
        onPreviewDocument({ ...docRef.current, elements: inserted });
        interactionRef.current = {
          kind: "line-point",
          pointerId: inter.pointerId,
          elementId: inter.elementId,
          pointIndex: inter.insertIndex,
          baseElements: inserted,
          changed: true,
        };
        scheduleOverlay();
        return;
      }
      case "line-point": {
        inter.changed = true;
        const pt = snapGrid && !event.ctrlKey ? snapPointToGrid(rawPt) : rawPt;
        const nextElements = inter.baseElements.map((el) => {
          if (el.id !== inter.elementId || el.kind !== "line") return el;
          const pts = getLinePoints(el).map((p) => ({ x: p.x, y: p.y }));
          const idx = inter.pointIndex;
          const isStart = idx === 0;
          const isEnd = idx === pts.length - 1;
          const neighbor = isStart ? pts[1] : pts[idx - 1];
          const constrained = event.shiftKey ? constrainLineEnd(neighbor, pt) : pt;

          let startBinding: LineBinding | null = el.startBinding ?? null;
          let endBinding: LineBinding | null = el.endBinding ?? null;
          let targetPt = constrained;

          if ((isStart || isEnd) && arrowBinding && !event.ctrlKey) {
            const cand = findBindingTarget(constrained, inter.baseElements, el.id, 18, neighbor);
            bindingHighlightRef.current = cand;
            if (isStart) startBinding = cand ? cand.binding : null;
            if (isEnd) endBinding = cand ? cand.binding : null;
            if (cand) targetPt = cand.snapPoint;
          } else {
            bindingHighlightRef.current = null;
            if (isStart) startBinding = null;
            if (isEnd) endBinding = null;
          }

          pts[idx] = targetPt;
          return withLinePoints({ ...el, startBinding, endBinding, labelPosition: undefined }, pts);
        });
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        scheduleOverlay();
        return;
      }
      case "callout-pointer": {
        inter.changed = true;
        const nextElements = inter.baseElements.map((el) => {
          if (el.id !== inter.elementId || el.kind !== "callout") return el;
          const dist = Math.hypot(rawPt.x - el.x, rawPt.y - el.y);
          return {
            ...el,
            pointer: dist > el.radius + 8 ? rawPt : null,
          };
        });
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        return;
      }
      case "marquee": {
        inter.current = rawPt;
        const box: Bounds = {
          x: Math.min(inter.start.x, rawPt.x),
          y: Math.min(inter.start.y, rawPt.y),
          width: Math.abs(rawPt.x - inter.start.x),
          height: Math.abs(rawPt.y - inter.start.y),
        };
        const hitIds = docRef.current.elements
          .filter((el) => {
            const wb = getElementWorldBounds(el);
            return selectionMode === "wrap" ? boundsContains(box, wb) : boundsIntersect(wb, box);
          })
          .map((el) => el.id);
        const expanded = inter.deepSelect
          ? hitIds
          : expandSelectionWithGroups(docRef.current.elements, hitIds);
        const merged = inter.additive
          ? [...new Set([...inter.initialSelection, ...expanded])]
          : expanded;
        onChangeSelection(merged);
        scheduleOverlay();
      }
    }
  };

  const finishInteraction = (event: PointerEvent<HTMLCanvasElement>) => {
    const inter = interactionRef.current;
    if (!inter || inter.pointerId !== event.pointerId) return;
    interactionRef.current = null;
    snapGuidesRef.current = [];
    bindingHighlightRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }

    switch (inter.kind) {
      case "pan":
        setCursorStyle(spacePressed || tool === "hand" ? "grab" : "default");
        break;
      case "crop-drag":
        break;
      case "stroke": {
        const pts = inter.element.points;
        if (inter.draw2shape) {
          const effFillMode: FillMode =
            fillColor !== "transparent" && fillMode === "none" ? "solid" : fillMode;
          const recognized = recognizeDrawnShape(pts, {
            color,
            fillColor: fillColor !== "transparent" ? fillColor : undefined,
            strokeWidth: strokeSize,
            fillMode: effFillMode,
            strokeStyle,
            cornerStyle,
          });
          if (recognized) {
            onCommitDocument({
              ...docRef.current,
              elements: [...docRef.current.elements, recognized],
            });
            onChangeSelection([recognized.id]);
            if (!toolLocked) onAutoSwitchToSelect();
            break;
          }
        }
        const finalPoints: StrokePoint[] =
          pts.length === 1 ? [pts[0], [pts[0][0] + 0.1, pts[0][1] + 0.1, pts[0][2]]] : pts;
        const finalEl: FreehandElement = { ...inter.element, points: finalPoints };
        onCommitDocument({
          ...docRef.current,
          elements: [...docRef.current.elements, finalEl],
        });
        break;
      }
      case "box": {
        if (inter.element.width >= 4 || inter.element.height >= 4) {
          onCommitDocument({
            ...docRef.current,
            elements: [...docRef.current.elements, inter.element],
          });
          onChangeSelection([inter.element.id]);
          if (!toolLocked) onAutoSwitchToSelect();
        }
        break;
      }
      case "line": {
        const pts = getLinePoints(inter.element);
        const len = Math.hypot(pts[1].x - pts[0].x, pts[1].y - pts[0].y);
        if (!inter.dragging && len < 6) {
          // 轻点开始连续单击多段折线绘制（Excalidraw Click-Click-Click 体验）
          polylineRef.current = {
            element: withLinePoints(inter.element, [inter.start]),
            previewPoint: inter.start,
          };
          break;
        }
        if (len >= 4) {
          onCommitDocument({
            ...docRef.current,
            elements: [...docRef.current.elements, inter.element],
          });
          onChangeSelection([inter.element.id]);
          if (!toolLocked) onAutoSwitchToSelect();
        }
        break;
      }
      case "callout": {
        onCommitDocument({
          ...docRef.current,
          elements: [...docRef.current.elements, inter.element],
        });
        break;
      }
      case "erase-object": {
        if (inter.erasedIds.size > 0) {
          const remaining = syncBoundArrows(
            docRef.current.elements.filter((el) => !inter.erasedIds.has(el.id)),
          );
          onCommitDocument({ ...docRef.current, elements: remaining });
          onChangeSelection(selectedIds.filter((id) => !inter.erasedIds.has(id)));
        }
        setErasingIds(new Set());
        break;
      }
      case "erase-partial": {
        if (inter.changed || inter.erasedObjectIds.size > 0) {
          const finalElements =
            inter.erasedObjectIds.size > 0
              ? syncBoundArrows(
                  docRef.current.elements.filter((el) => !inter.erasedObjectIds.has(el.id)),
                )
              : docRef.current.elements;
          onCommitDocument(
            { ...docRef.current, elements: finalElements },
            beforeDragDocRef.current ?? undefined,
          );
          if (inter.erasedObjectIds.size > 0) {
            onChangeSelection(selectedIds.filter((id) => !inter.erasedObjectIds.has(id)));
          }
        }
        beforeDragDocRef.current = null;
        setErasingIds(new Set());
        break;
      }
      case "line-midpoint-pending":
        beforeDragDocRef.current = null;
        break;
      case "move":
      case "resize":
      case "rotate":
      case "line-point":
      case "callout-pointer": {
        const didChange = inter.kind === "move" ? inter.moved : inter.changed;
        if (didChange && beforeDragDocRef.current) {
          onCommitDocument(docRef.current, beforeDragDocRef.current);
        }
        beforeDragDocRef.current = null;
        break;
      }
      case "marquee":
        break;
    }
    scheduleOverlay();
  };

  const handleDoubleClick = (event: React.MouseEvent<HTMLCanvasElement>) => {
    // 连续折线绘制中双击结束并提交
    if (polylineRef.current) {
      finishPolylineBuild(true);
      return;
    }
    if (cropRef.current || eyedropperActive) return;

    const pt = clientToCanvas(event.clientX, event.clientY);

    // 选区中双击某中间拐点直接删除该拐点
    if (tool === "select" && selectedIds.length === 1) {
      const sel = docRef.current.elements.find((el) => el.id === selectedIds[0]);
      if (sel?.kind === "line" && !sel.locked) {
        const pts = getLinePoints(sel);
        const tol = HANDLE_HIT_PX / Math.max(0.1, layoutRef.current.scale);
        for (let i = 1; i < pts.length - 1; i++) {
          if (Math.hypot(pt.x - pts[i].x, pt.y - pts[i].y) <= tol * 1.2) {
            const nextPts = pts.filter((_, idx) => idx !== i);
            onCommitDocument({
              ...docRef.current,
              elements: docRef.current.elements.map((el) =>
                el.id === sel.id && el.kind === "line" ? withLinePoints(el, nextPts) : el,
              ),
            });
            return;
          }
        }
      }
    }

    if (tool !== "select" && tool !== "text") return;
    const hit = findHitElement(pt, true);
    if (hit) {
      if (hit.kind === "image" && !hit.locked) {
        setCropSession({
          target: { kind: "image", elementId: hit.id },
          fullBounds: { x: hit.x, y: hit.y, width: hit.width, height: hit.height },
          cropRect: { x: hit.x, y: hit.y, width: hit.width, height: hit.height },
        });
        return;
      }
      if (openEditorForElement(hit)) return;
    }

    // 空白处双击直接新建独立文字（Excalidraw 核心 QoL）
    setEditor({
      kind: "standalone",
      elementId: null,
      x: pt.x,
      y: pt.y,
      value: "",
    });
  };

  // 计算内联编辑器的屏幕几何与样式
  const editorLayout = useMemo(() => {
    if (!editor) return null;
    const { scale } = layout;

    if (editor.kind === "standalone") {
      const pos = canvasToStage({ x: editor.x, y: editor.y });
      const measured = measureTextBounds({
        x: editor.x,
        y: editor.y,
        text: editor.value || "M",
        fontSize,
        fontFamily,
        pill: textPill,
        width: editor.width,
      });
      const scaledFont = Math.max(10, fontSize * scale);
      const padX = measured.padX * scale;
      const padY = measured.padY * scale;
      const pill = resolveTextPillPalette(color, doc.background, doc.backgroundColor);
      return {
        left: pos.x - padX,
        top: pos.y - padY,
        width: editor.width ? editor.width * scale + padX * 2 : undefined,
        minWidth: Math.max(76, measured.bounds.width * scale + 28),
        minHeight: Math.max(scaledFont * 1.4, measured.bounds.height * scale),
        fontSize: scaledFont,
        lineHeight: scaledFont * TEXT_LINE_HEIGHT_RATIO,
        fontFamily: resolveFontFamily(fontFamily),
        color,
        textAlign,
        paddingLeft: padX,
        paddingRight: padX,
        paddingTop: padY,
        paddingBottom: padY,
        backgroundColor: textPill ? pill.bg : "transparent",
        wrap: Boolean(editor.width),
      };
    }

    if (editor.kind === "bound-box") {
      const box = doc.elements.find(
        (el): el is BoxShapeElement => el.id === editor.elementId && el.kind === "box",
      );
      if (!box) return null;
      const local = getElementLocalBounds(box);
      const fs = box.boundText?.fontSize ?? Math.min(24, Math.max(16, Math.round(fontSize * 0.72)));
      const fam = box.boundText?.fontFamily ?? fontFamily;
      const align = box.boundText?.align ?? "center";
      const padX = Math.max(10, box.strokeWidth + 8);
      const maxW = Math.max(
        fs,
        (box.shape === "ellipse" || box.shape === "diamond" ? local.width * 0.72 : local.width) -
          padX * 2,
      );
      const laid = layoutTextLines(editor.value || "M", fs, fam, maxW);
      const totalH = laid.lines.length * laid.lineHeight;
      const topCanvas = local.y + (local.height - totalH) / 2;
      const leftCanvas = local.x + (local.width - maxW) / 2;
      const pos = canvasToStage({ x: leftCanvas, y: topCanvas });
      const scaledFont = Math.max(10, fs * scale);
      const ink =
        box.boundText?.color ??
        (box.fillMode === "solid"
          ? colorLuminance(
              box.fillColor && box.fillColor !== "transparent" ? box.fillColor : box.color,
            ) > 0.55
            ? "#111111"
            : "#ffffff"
          : box.color);
      return {
        left: pos.x,
        top: pos.y,
        width: Math.max(48, maxW * scale),
        minWidth: Math.max(48, maxW * scale),
        minHeight: Math.max(scaledFont * 1.4, totalH * scale),
        fontSize: scaledFont,
        lineHeight: scaledFont * TEXT_LINE_HEIGHT_RATIO,
        fontFamily: resolveFontFamily(fam),
        color: ink,
        textAlign: align,
        paddingLeft: 2,
        paddingRight: 2,
        paddingTop: 0,
        paddingBottom: 0,
        backgroundColor: "transparent",
        wrap: true,
      };
    }

    if (editor.kind === "line-label") {
      const line = doc.elements.find(
        (el): el is LineElement => el.id === editor.elementId && el.kind === "line",
      );
      if (!line) return null;
      const { pathPoints } = getLineRenderPoints(line, doc.elements);
      const mid = canvasToStage(getLineLabelCenter(line, pathPoints));
      const fs = line.label?.fontSize ?? 16;
      const scaledFont = Math.max(10, fs * scale);
      const bgHex = resolveCanvasBgHex(doc, hostDark);
      return {
        left: mid.x - 64,
        top: mid.y - scaledFont * 0.85,
        width: 128,
        minWidth: 96,
        minHeight: scaledFont * 1.5,
        fontSize: scaledFont,
        lineHeight: scaledFont * TEXT_LINE_HEIGHT_RATIO,
        fontFamily: resolveFontFamily(line.label?.fontFamily ?? fontFamily),
        color: line.label?.color ?? line.color,
        textAlign: "center" as TextAlign,
        paddingLeft: 6,
        paddingRight: 6,
        paddingTop: 2,
        paddingBottom: 2,
        backgroundColor: bgHex,
        wrap: false,
      };
    }

    if (editor.kind === "frame-title") {
      const frame = doc.elements.find(
        (el): el is FrameElement => el.id === editor.elementId && el.kind === "frame",
      );
      if (!frame) return null;
      const pos = canvasToStage({ x: frame.x + 12, y: frame.y + 8 });
      const scaledFont = Math.max(11, 13 * scale);
      return {
        left: pos.x,
        top: pos.y,
        width: Math.max(110, Math.min(240, (frame.width - 24) * scale)),
        minWidth: 110,
        minHeight: scaledFont * 1.6,
        fontSize: scaledFont,
        lineHeight: scaledFont * 1.3,
        fontFamily: resolveFontFamily("sans"),
        color: frame.color,
        textAlign: "left" as TextAlign,
        paddingLeft: 6,
        paddingRight: 6,
        paddingTop: 2,
        paddingBottom: 2,
        backgroundColor: resolveCanvasBgHex(doc, hostDark),
        wrap: false,
      };
    }

    // callout-number
    const callout = doc.elements.find(
      (el): el is CalloutElement => el.id === editor.elementId && el.kind === "callout",
    );
    if (!callout) return null;
    const pos = canvasToStage({ x: callout.x, y: callout.y });
    const size = Math.max(28, callout.radius * 2 * scale);
    return {
      left: pos.x - size / 2,
      top: pos.y - size / 2,
      width: size,
      minWidth: size,
      minHeight: size,
      fontSize: Math.max(12, callout.radius * 1.05 * scale),
      lineHeight: size,
      fontFamily: resolveFontFamily("sans"),
      color: colorLuminance(callout.color) > 0.6 ? "#111111" : "#ffffff",
      textAlign: "center" as TextAlign,
      paddingLeft: 0,
      paddingRight: 0,
      paddingTop: 0,
      paddingBottom: 0,
      backgroundColor: callout.color,
      wrap: false,
    };
  }, [
    editor,
    layout,
    canvasToStage,
    fontSize,
    fontFamily,
    textAlign,
    color,
    textPill,
    doc,
    hostDark,
  ]);

  return (
    <div
      ref={stageRef}
      className="relative size-full overflow-hidden bg-panel select-none"
      onPointerLeave={() => {
        hoverPointRef.current = null;
        if (tool === "eraser") scheduleOverlay();
      }}
    >
      <canvas ref={staticCanvasRef} className="pointer-events-none absolute inset-0 size-full" />
      <canvas
        ref={overlayCanvasRef}
        className="absolute inset-0 size-full touch-none"
        style={{ cursor: eyedropperActive ? "crosshair" : spacePressed ? "grab" : cursorStyle }}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={finishInteraction}
        onPointerCancel={finishInteraction}
        onDoubleClick={handleDoubleClick}
      />

      {/* 裁剪确认浮条 */}
      {cropSession && (
        <div className="pointer-events-auto absolute top-20 left-1/2 z-30 flex -translate-x-1/2 items-center gap-1.5 rounded-full bg-popover/95 px-2.5 py-1 text-xs text-foreground backdrop-blur-md shadow-[var(--elevation-popover)]">
          <span className="px-1 text-muted-foreground">
            {Math.round(cropSession.cropRect.width)} × {Math.round(cropSession.cropRect.height)}
          </span>
          <button
            type="button"
            onClick={() => setCropSession(null)}
            className="rounded-full px-2.5 py-1 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            Cancel
          </button>
          <button
            type="button"
            onClick={applyCropSession}
            className="rounded-full bg-primary px-3 py-1 text-xs font-medium text-primary-foreground transition-colors hover:bg-primary/85"
          >
            Apply crop
          </button>
        </div>
      )}

      {/* 统一内联文本/序号编辑器 */}
      {editor && editorLayout && (
        <textarea
          ref={textareaRef}
          value={editor.value}
          onChange={(event) =>
            setEditor((prev) => (prev ? { ...prev, value: event.target.value } : null))
          }
          onBlur={commitEditor}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              event.nativeEvent.stopImmediatePropagation();
              commitEditor();
            } else if (
              event.key === "Enter" &&
              (editor.kind === "callout-number" ||
                editor.kind === "frame-title" ||
                event.ctrlKey ||
                event.metaKey)
            ) {
              event.preventDefault();
              event.stopPropagation();
              event.nativeEvent.stopImmediatePropagation();
              commitEditor();
            }
          }}
          rows={Math.max(1, editor.value.split("\n").length)}
          style={{
            left: editorLayout.left,
            top: editorLayout.top,
            width: editorLayout.width,
            minWidth: editorLayout.minWidth,
            minHeight: editorLayout.minHeight,
            fontSize: editorLayout.fontSize,
            lineHeight: `${editorLayout.lineHeight}px`,
            fontFamily: editorLayout.fontFamily,
            color: editorLayout.color,
            textAlign: editorLayout.textAlign,
            paddingLeft: editorLayout.paddingLeft,
            paddingRight: editorLayout.paddingRight,
            paddingTop: editorLayout.paddingTop,
            paddingBottom: editorLayout.paddingBottom,
            backgroundColor: editorLayout.backgroundColor,
          }}
          className={cn(
            "absolute z-30 resize-none overflow-hidden rounded-lg font-medium outline-none ring-1 ring-brand/60",
            editorLayout.wrap ? "whitespace-pre-wrap break-words" : "whitespace-pre",
            editor.kind === "callout-number" && "rounded-full",
          )}
        />
      )}
    </div>
  );
}
