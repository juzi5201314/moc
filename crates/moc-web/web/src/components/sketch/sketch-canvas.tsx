// 画板双层交互画布：
// - 静态层（staticCanvas）：仅在文档/视口/图片就绪变化时重绘底图与已落定元素；
// - 交互层（overlayCanvas）：承载 60fps 手绘实时笔迹、形状预览、选框/缩放旋转控点、框选与橡皮轨迹；
// - 文字编辑通过同步缩放位置的原生 textarea 实现，保证输入法与多行编辑体验。

import { nanoid } from "nanoid";
import {
  type PointerEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { cn } from "@/lib/utils";
import {
  boundsIntersect,
  colorLuminance,
  constrainLineEnd,
  drawElement,
  getBoundsCenter,
  getElementLocalBounds,
  getElementWorldBounds,
  hitTestElement,
  measureTextBounds,
  renderDocument,
  resizeElementInBounds,
  rotatePoint,
  segmentHitsElement,
  snapAngle,
  TEXT_LINE_HEIGHT_RATIO,
  translateElement,
  unionBounds,
} from "./geometry";
import {
  type Bounds,
  type BoxShapeElement,
  type BrushKind,
  type CalloutElement,
  type FillMode,
  type FreehandElement,
  type LineElement,
  nextCalloutNumber,
  type Point,
  type ShapeKind,
  type SketchDocument,
  type SketchElement,
  type SketchTool,
  type StrokePoint,
  type StrokeStyle,
  type TextElement,
} from "./types";

const MIN_ZOOM = 0.25;
const MAX_ZOOM = 4;
const HANDLE_HIT_PX = 10;
const ROTATE_OFFSET_PX = 26;
const SAFE_PAD_X = 112;
const SAFE_PAD_Y = 148;

type ResizeHandle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

type ViewTransform = { zoom: number; panX: number; panY: number };

type Interaction =
  | { kind: "pan"; pointerId: number; lastX: number; lastY: number }
  | { kind: "stroke"; pointerId: number; element: FreehandElement; startPoint: Point }
  | {
      kind: "box";
      pointerId: number;
      start: Point;
      element: BoxShapeElement;
    }
  | {
      kind: "line";
      pointerId: number;
      start: Point;
      element: LineElement;
    }
  | {
      kind: "erase";
      pointerId: number;
      lastPoint: Point;
      trail: Point[];
      erasedIds: Set<string>;
    }
  | {
      kind: "move";
      pointerId: number;
      start: Point;
      baseElements: SketchElement[];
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
      preserveAspect: boolean;
      changed: boolean;
    }
  | {
      kind: "rotate";
      pointerId: number;
      elementId: string;
      center: Point;
      startPointerAngle: number;
      initialRotation: number;
      baseElements: SketchElement[];
      changed: boolean;
    }
  | {
      kind: "line-end";
      pointerId: number;
      elementId: string;
      end: "start" | "end";
      baseElements: SketchElement[];
      changed: boolean;
    }
  | {
      kind: "marquee";
      pointerId: number;
      start: Point;
      current: Point;
      additive: boolean;
      initialSelection: string[];
    };

type TextEditorState = {
  /** 存在表示正在编辑已有文字元素；为空表示新建文字。 */
  elementId: string | null;
  x: number;
  y: number;
  value: string;
};

export type SketchCanvasProps = {
  document: SketchDocument;
  tool: SketchTool;
  brushKind: BrushKind;
  shapeKind: ShapeKind;
  color: string;
  strokeSize: number;
  fontSize: number;
  fillMode: FillMode;
  strokeStyle: StrokeStyle;
  textPill: boolean;
  selectedIds: string[];
  spacePressed: boolean;
  view: ViewTransform;
  imageCache: Map<string, HTMLImageElement>;
  imageRevision: number;
  onChangeView: (updater: (prev: ViewTransform) => ViewTransform) => void;
  onChangeSelection: (ids: string[]) => void;
  onPreviewDocument: (next: SketchDocument) => void;
  onCommitDocument: (next: SketchDocument, prev?: SketchDocument) => void;
  onEditingTextChange: (editing: boolean) => void;
  onSyncTextStyle: (style: { color: string; fontSize: number; pill: boolean }) => void;
};

function clampZoom(z: number): number {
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
): Bounds {
  let left = initial.x;
  let right = initial.x + initial.width;
  let top = initial.y;
  let bottom = initial.y + initial.height;

  if (handle.includes("w")) left = Math.min(point.x, right - 8);
  if (handle.includes("e")) right = Math.max(point.x, left + 8);
  if (handle.includes("n")) top = Math.min(point.y, bottom - 8);
  if (handle.includes("s")) bottom = Math.max(point.y, top + 8);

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
      if (handle.includes("w")) left = right - width;
      if (handle.includes("n")) top = bottom - height;
    } else if (handle === "e" || handle === "w") {
      height = width / ratio;
      top = initial.y + (initial.height - height) / 2;
    } else {
      width = height * ratio;
      left = initial.x + (initial.width - width) / 2;
    }
  }

  return { x: left, y: top, width, height };
}

export function SketchCanvas({
  document: doc,
  tool,
  brushKind,
  shapeKind,
  color,
  strokeSize,
  fontSize,
  fillMode,
  strokeStyle,
  textPill,
  selectedIds,
  spacePressed,
  view,
  imageCache,
  imageRevision,
  onChangeView,
  onChangeSelection,
  onPreviewDocument,
  onCommitDocument,
  onEditingTextChange,
  onSyncTextStyle,
}: SketchCanvasProps) {
  const stageRef = useRef<HTMLDivElement>(null);
  const staticCanvasRef = useRef<HTMLCanvasElement>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  const [stageSize, setStageSize] = useState({ width: 800, height: 600 });
  const [textEditor, setTextEditor] = useState<TextEditorState | null>(null);
  const [erasingIds, setErasingIds] = useState<ReadonlySet<string>>(() => new Set());
  const [cursorStyle, setCursorStyle] = useState<string>("crosshair");

  const interactionRef = useRef<Interaction | null>(null);
  /** 拖拽修改开始前的完整文档快照，用于松手时准确入 Undo 栈。 */
  const beforeDragDocRef = useRef<SketchDocument | null>(null);
  const docRef = useRef(doc);
  docRef.current = doc;
  const textEditorRef = useRef<TextEditorState | null>(null);
  textEditorRef.current = textEditor;
  const textStyleRef = useRef({ color, fontSize, pill: textPill });
  textStyleRef.current = { color, fontSize, pill: textPill };
  const hoverPointRef = useRef<Point | null>(null);
  const overlayRafRef = useRef<number | null>(null);

  useEffect(() => {
    onEditingTextChange(textEditor !== null);
  }, [textEditor, onEditingTextChange]);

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

  // 视口几何参数（窄屏底部工具栏折行时留出额外垂直安全区，避免遮挡画布底边）
  const layout = useMemo(() => {
    const padX = stageSize.width < 640 ? 76 : SAFE_PAD_X;
    const padY = stageSize.width < 640 ? 188 : SAFE_PAD_Y;
    const availW = Math.max(120, stageSize.width - padX);
    const availH = Math.max(120, stageSize.height - padY);
    const fitScale = Math.min(availW / doc.width, availH / doc.height);
    const scale = fitScale * view.zoom;
    const paperWidth = doc.width * scale;
    const paperHeight = doc.height * scale;
    const paperLeft = stageSize.width / 2 + view.panX - paperWidth / 2;
    const paperTop = stageSize.height / 2 + view.panY - paperHeight / 2;
    return { fitScale, scale, paperLeft, paperTop, paperWidth, paperHeight };
  }, [stageSize.width, stageSize.height, doc.width, doc.height, view.zoom, view.panX, view.panY]);

  const layoutRef = useRef(layout);
  layoutRef.current = layout;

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

  // 滚轮缩放（直接滚轮缩放以鼠标为中心，兼容 Ctrl+滚轮双指捏合）
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const handleWheel = (event: WheelEvent) => {
      event.preventDefault();
      if (event.deltaY === 0 && event.deltaX === 0) return;
      const rect = stage.getBoundingClientRect();
      // 触控板双指平移（无 Ctrl 且有横向滚动）或按 Ctrl/鼠标滚轮缩放
      const isPinchOrMouseWheel = event.ctrlKey || event.metaKey || Math.abs(event.deltaX) === 0;
      if (!isPinchOrMouseWheel) {
        onChangeView((prev) => ({
          ...prev,
          panX: prev.panX - event.deltaX,
          panY: prev.panY - event.deltaY,
        }));
        return;
      }
      const factor = event.deltaY < 0 ? 1.12 : 1 / 1.12;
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
  }, [onChangeView]);

  // 1. 静态层绘制（文档/视口/正在编辑的文字/橡皮擦预标灰/图片加载变化时重绘）
  const hiddenIds = useMemo(() => {
    if (!textEditor?.elementId) return undefined;
    return new Set([textEditor.elementId]);
  }, [textEditor?.elementId]);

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

    const { paperLeft, paperTop, paperWidth, paperHeight, scale } = layout;

    // 纸面轻阴影与发丝轮廓
    ctx.save();
    ctx.shadowColor = "rgba(0, 0, 0, 0.12)";
    ctx.shadowBlur = 24;
    ctx.shadowOffsetY = 6;
    ctx.fillStyle = doc.background === "dark" ? "#18181b" : "#ffffff";
    ctx.fillRect(paperLeft, paperTop, paperWidth, paperHeight);
    ctx.restore();

    // 裁切到纸面内渲染文档
    ctx.save();
    ctx.beginPath();
    ctx.rect(paperLeft, paperTop, paperWidth, paperHeight);
    ctx.clip();
    ctx.translate(paperLeft, paperTop);
    ctx.scale(scale, scale);
    renderDocument(ctx, doc, getImage, {
      forExport: false,
      hiddenIds,
      dimmedIds: erasingIds.size > 0 ? erasingIds : undefined,
    });
    ctx.restore();

    // 纸面外发丝描边
    ctx.save();
    ctx.strokeStyle = "rgba(128, 128, 128, 0.22)";
    ctx.lineWidth = 1;
    ctx.strokeRect(paperLeft + 0.5, paperTop + 0.5, paperWidth - 1, paperHeight - 1);
    ctx.restore();
  }, [doc, stageSize, layout, getImage, hiddenIds, erasingIds, imageRevision]);

  // 2. 交互叠加层绘制函数（由 rAF 驱动，保持 60fps 零 React 渲染压力）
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

    const { paperLeft, paperTop, paperWidth, paperHeight, scale } = layoutRef.current;
    const inter = interactionRef.current;

    // 实时绘制中的笔触或形状
    if (inter && (inter.kind === "stroke" || inter.kind === "box" || inter.kind === "line")) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(paperLeft, paperTop, paperWidth, paperHeight);
      ctx.clip();
      ctx.translate(paperLeft, paperTop);
      ctx.scale(scale, scale);
      drawElement(ctx, inter.element, getImage);
      ctx.restore();
    }

    // 橡皮擦轨迹与光标
    if (inter?.kind === "erase" && inter.trail.length > 1) {
      ctx.save();
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.strokeStyle = "rgba(113, 113, 122, 0.35)";
      ctx.lineWidth = Math.max(8, strokeSize * 1.4 * scale);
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

    if (tool === "eraser" && hoverPointRef.current && !spacePressed) {
      const center = canvasToStage(hoverPointRef.current);
      const r = Math.max(6, strokeSize * 0.9 * scale);
      ctx.save();
      ctx.beginPath();
      ctx.arc(center.x, center.y, r, 0, Math.PI * 2);
      ctx.strokeStyle = "rgba(113, 113, 122, 0.7)";
      ctx.fillStyle = "rgba(255, 255, 255, 0.35)";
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

    // 选中框与控点（仅在 select 工具且非拖拽橡皮时绘制）
    if (tool === "select" && selectedIds.length > 0 && !textEditor) {
      const selected = docRef.current.elements.filter((el) => selectedIds.includes(el.id));
      if (selected.length === 1 && selected[0].kind === "line") {
        // 单选直线/箭头：画两端端点圆控点
        const line = selected[0];
        const p1 = canvasToStage({ x: line.x1, y: line.y1 });
        const p2 = canvasToStage({ x: line.x2, y: line.y2 });
        ctx.save();
        ctx.strokeStyle = "#3b6ff5";
        ctx.lineWidth = 1;
        ctx.setLineDash([4, 3]);
        ctx.beginPath();
        ctx.moveTo(p1.x, p1.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.stroke();
        ctx.setLineDash([]);
        for (const p of [p1, p2]) {
          ctx.beginPath();
          ctx.arc(p.x, p.y, 5, 0, Math.PI * 2);
          ctx.fillStyle = "#ffffff";
          ctx.fill();
          ctx.lineWidth = 1.75;
          ctx.strokeStyle = "#3b6ff5";
          ctx.stroke();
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
          ctx.translate(centerStage.x, centerStage.y);
          if (rotation) ctx.rotate(rotation);

          ctx.strokeStyle = "#3b6ff5";
          ctx.lineWidth = 1.25;
          ctx.strokeRect(-sx / 2, -sy / 2, sx, sy);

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

          // 单选时绘制顶部旋转控点
          if (single) {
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
          }
          ctx.restore();
        }
      }
    }
  }, [stageSize, tool, selectedIds, strokeSize, spacePressed, textEditor, getImage, canvasToStage]);

  const scheduleOverlay = useCallback(() => {
    if (overlayRafRef.current !== null) return;
    overlayRafRef.current = requestAnimationFrame(() => {
      overlayRafRef.current = null;
      paintOverlay();
    });
  }, [paintOverlay]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 文档或视口几何变化时同步重绘叠加选框
  useEffect(() => {
    paintOverlay();
  }, [paintOverlay, doc, layout]);

  useEffect(
    () => () => {
      if (overlayRafRef.current !== null) cancelAnimationFrame(overlayRafRef.current);
    },
    [],
  );

  // 提交当前内联文字编辑器（用 ref 防止 Escape/Ctrl+Enter 与 blur 竞态双次提交，且避免在 state updater 内触发父组件更新）
  const commitTextEditor = useCallback(() => {
    const current = textEditorRef.current;
    if (!current) return;
    textEditorRef.current = null;
    setTextEditor(null);

    const style = textStyleRef.current;
    const trimmed = current.value.trimEnd();
    const base = docRef.current;
    if (current.elementId) {
      if (!trimmed.trim()) {
        onCommitDocument({
          ...base,
          elements: base.elements.filter((el) => el.id !== current.elementId),
        });
        onChangeSelection([]);
      } else {
        onCommitDocument({
          ...base,
          elements: base.elements.map((el) =>
            el.id === current.elementId && el.kind === "text"
              ? {
                  ...el,
                  text: trimmed,
                  color: style.color,
                  fontSize: style.fontSize,
                  pill: style.pill,
                }
              : el,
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
        pill: style.pill,
        rotation: 0,
        opacity: 1,
      };
      onCommitDocument({ ...base, elements: [...base.elements, nextEl] });
      onChangeSelection([nextEl.id]);
    }
  }, [onCommitDocument, onChangeSelection]);

  // 选中文字工具以外的工具时自动提交正在输入的文字
  useEffect(() => {
    if (tool !== "text" && tool !== "select" && textEditor) {
      commitTextEditor();
    }
  }, [tool, textEditor, commitTextEditor]);

  // 打开或切换到新的文字编辑器实例时自动聚焦
  const textEditorKey = textEditor
    ? `${textEditor.elementId ?? "new"}:${textEditor.x}:${textEditor.y}`
    : null;
  useEffect(() => {
    if (!textEditorKey) return;
    const frame = requestAnimationFrame(() => {
      const ta = textareaRef.current;
      if (!ta) return;
      ta.focus();
      ta.setSelectionRange(ta.value.length, ta.value.length);
    });
    return () => cancelAnimationFrame(frame);
  }, [textEditorKey]);

  // 检测命中选区控点
  const hitTestControls = useCallback(
    (
      canvasPt: Point,
    ):
      | { kind: "rotate"; el: SketchElement }
      | { kind: "line-end"; el: LineElement; end: "start" | "end" }
      | {
          kind: "resize";
          handle: ResizeHandle;
          bounds: Bounds;
          rotation: number;
          center: Point;
          preserveAspect: boolean;
        }
      | null => {
      if (tool !== "select" || selectedIds.length === 0) return null;
      const selected = docRef.current.elements.filter((el) => selectedIds.includes(el.id));
      if (selected.length === 0) return null;
      const { scale } = layoutRef.current;
      const tol = HANDLE_HIT_PX / Math.max(0.1, scale);

      if (selected.length === 1 && selected[0].kind === "line") {
        const line = selected[0];
        if (Math.hypot(canvasPt.x - line.x1, canvasPt.y - line.y1) <= tol) {
          return { kind: "line-end", el: line, end: "start" };
        }
        if (Math.hypot(canvasPt.x - line.x2, canvasPt.y - line.y2) <= tol) {
          return { kind: "line-end", el: line, end: "end" };
        }
        return null;
      }

      const single = selected.length === 1 ? selected[0] : null;
      const bounds = single
        ? getElementLocalBounds(single)
        : unionBounds(selected.map(getElementWorldBounds));
      if (!bounds) return null;

      const rotation = single?.rotation ?? 0;
      const center = getBoundsCenter(bounds);
      const localPt = rotation ? rotatePoint(canvasPt, center, -rotation) : canvasPt;

      if (single) {
        const rotHandle = {
          x: bounds.x + bounds.width / 2,
          y: bounds.y - ROTATE_OFFSET_PX / Math.max(0.1, scale),
        };
        if (Math.hypot(localPt.x - rotHandle.x, localPt.y - rotHandle.y) <= tol * 1.1) {
          return { kind: "rotate", el: single };
        }
      }

      const handles = handlePositions(bounds);
      for (const [handle, hp] of Object.entries(handles) as [ResizeHandle, Point][]) {
        if (Math.hypot(localPt.x - hp.x, localPt.y - hp.y) <= tol) {
          const preserveAspect = Boolean(
            single &&
              (single.kind === "image" || single.kind === "callout" || single.kind === "text"),
          );
          return { kind: "resize", handle, bounds, rotation, center, preserveAspect };
        }
      }
      return null;
    },
    [tool, selectedIds],
  );

  // 从顶到底查找命中的元素
  const findHitElement = useCallback((canvasPt: Point): SketchElement | null => {
    const tol = 10 / Math.max(0.15, layoutRef.current.scale);
    const list = docRef.current.elements;
    for (let i = list.length - 1; i >= 0; i--) {
      if (hitTestElement(list[i], canvasPt, tol)) return list[i];
    }
    return null;
  }, []);

  const handlePointerDown = (event: PointerEvent<HTMLCanvasElement>) => {
    if (event.button === 2) return;
    if (textEditor) {
      commitTextEditor();
      return;
    }

    const isPan = spacePressed || event.button === 1;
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
    const pt = clientToCanvas(event.clientX, event.clientY);

    if (tool === "brush") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const pressure = event.pointerType === "pen" ? Math.max(0.05, event.pressure) : 0.5;
      const el: FreehandElement = {
        id: nanoid(),
        kind: "stroke",
        brush: brushKind,
        color,
        size: strokeSize,
        opacity: brushKind === "highlighter" ? 0.34 : 1,
        rotation: 0,
        points: [[pt.x, pt.y, pressure]],
      };
      interactionRef.current = {
        kind: "stroke",
        pointerId: event.pointerId,
        element: el,
        startPoint: pt,
      };
      scheduleOverlay();
      return;
    }

    if (tool === "shape") {
      if (shapeKind === "callout") {
        const radius = Math.max(16, Math.min(44, 13 + strokeSize * 1.35));
        const callout: CalloutElement = {
          id: nanoid(),
          kind: "callout",
          x: pt.x,
          y: pt.y,
          radius,
          number: nextCalloutNumber(docRef.current.elements),
          color,
          rotation: 0,
          opacity: 1,
        };
        onCommitDocument({
          ...docRef.current,
          elements: [...docRef.current.elements, callout],
        });
        return;
      }
      event.currentTarget.setPointerCapture(event.pointerId);
      if (shapeKind === "rect" || shapeKind === "ellipse") {
        const el: BoxShapeElement = {
          id: nanoid(),
          kind: "box",
          shape: shapeKind,
          x: pt.x,
          y: pt.y,
          width: 0,
          height: 0,
          color,
          strokeWidth: strokeSize,
          fillMode,
          strokeStyle,
          rotation: 0,
          opacity: 1,
        };
        interactionRef.current = {
          kind: "box",
          pointerId: event.pointerId,
          start: pt,
          element: el,
        };
      } else {
        const el: LineElement = {
          id: nanoid(),
          kind: "line",
          shape: shapeKind,
          x1: pt.x,
          y1: pt.y,
          x2: pt.x,
          y2: pt.y,
          color,
          strokeWidth: strokeSize,
          strokeStyle,
          rotation: 0,
          opacity: 1,
        };
        interactionRef.current = {
          kind: "line",
          pointerId: event.pointerId,
          start: pt,
          element: el,
        };
      }
      scheduleOverlay();
      return;
    }

    if (tool === "text") {
      const hit = findHitElement(pt);
      if (hit?.kind === "text") {
        onSyncTextStyle({ color: hit.color, fontSize: hit.fontSize, pill: hit.pill });
        setTextEditor({
          elementId: hit.id,
          x: hit.x,
          y: hit.y,
          value: hit.text,
        });
        onChangeSelection([hit.id]);
      } else {
        setTextEditor({
          elementId: null,
          x: pt.x,
          y: pt.y,
          value: "",
        });
      }
      return;
    }

    if (tool === "eraser") {
      event.currentTarget.setPointerCapture(event.pointerId);
      const radius = Math.max(8, strokeSize * 0.9);
      const hitSet = new Set<string>();
      for (const el of docRef.current.elements) {
        if (segmentHitsElement(el, pt, pt, radius)) hitSet.add(el.id);
      }
      interactionRef.current = {
        kind: "erase",
        pointerId: event.pointerId,
        lastPoint: pt,
        trail: [pt],
        erasedIds: hitSet,
      };
      if (hitSet.size > 0) setErasingIds(new Set(hitSet));
      scheduleOverlay();
      return;
    }

    // select 工具
    const ctrl = hitTestControls(pt);
    if (ctrl) {
      event.currentTarget.setPointerCapture(event.pointerId);
      beforeDragDocRef.current = docRef.current;
      if (ctrl.kind === "line-end") {
        interactionRef.current = {
          kind: "line-end",
          pointerId: event.pointerId,
          elementId: ctrl.el.id,
          end: ctrl.end,
          baseElements: docRef.current.elements,
          changed: false,
        };
      } else if (ctrl.kind === "rotate") {
        const local = getElementLocalBounds(ctrl.el);
        const center = getBoundsCenter(local);
        interactionRef.current = {
          kind: "rotate",
          pointerId: event.pointerId,
          elementId: ctrl.el.id,
          center,
          startPointerAngle: Math.atan2(pt.y - center.y, pt.x - center.x),
          initialRotation: ctrl.el.rotation,
          baseElements: docRef.current.elements,
          changed: false,
        };
      } else {
        interactionRef.current = {
          kind: "resize",
          pointerId: event.pointerId,
          handle: ctrl.handle,
          initialBounds: ctrl.bounds,
          rotation: ctrl.rotation,
          center: ctrl.center,
          baseElements: docRef.current.elements,
          preserveAspect: ctrl.preserveAspect,
          changed: false,
        };
      }
      return;
    }

    const hit = findHitElement(pt);
    if (hit) {
      event.currentTarget.setPointerCapture(event.pointerId);
      let nextSelection = selectedIds;
      if (event.shiftKey) {
        nextSelection = selectedIds.includes(hit.id)
          ? selectedIds.filter((id) => id !== hit.id)
          : [...selectedIds, hit.id];
        onChangeSelection(nextSelection);
      } else if (!selectedIds.includes(hit.id)) {
        nextSelection = [hit.id];
        onChangeSelection(nextSelection);
      }

      // Alt + 拖拽：原地克隆选中元素并拖动副本
      let baseElements = docRef.current.elements;
      beforeDragDocRef.current = docRef.current;
      if (event.altKey && nextSelection.length > 0) {
        const clones: SketchElement[] = [];
        const cloneIds: string[] = [];
        for (const el of baseElements) {
          if (!nextSelection.includes(el.id)) continue;
          const id = nanoid();
          cloneIds.push(id);
          clones.push(
            el.kind === "stroke"
              ? { ...el, id, points: el.points.map((p) => [p[0], p[1], p[2]] as StrokePoint) }
              : { ...el, id },
          );
        }
        baseElements = [...baseElements, ...clones];
        onChangeSelection(cloneIds);
        onPreviewDocument({ ...docRef.current, elements: baseElements });
      }

      interactionRef.current = {
        kind: "move",
        pointerId: event.pointerId,
        start: pt,
        baseElements,
        moved: event.altKey,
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
      start: pt,
      current: pt,
      additive: event.shiftKey,
      initialSelection: event.shiftKey ? selectedIds : [],
    };
    scheduleOverlay();
  };

  const handlePointerMove = (event: PointerEvent<HTMLCanvasElement>) => {
    const pt = clientToCanvas(event.clientX, event.clientY);
    hoverPointRef.current = pt;
    const inter = interactionRef.current;

    if (!inter) {
      if (spacePressed) {
        setCursorStyle("grab");
      } else if (tool === "select") {
        const ctrl = hitTestControls(pt);
        if (ctrl?.kind === "rotate") setCursorStyle("grab");
        else if (ctrl?.kind === "line-end") setCursorStyle("move");
        else if (ctrl?.kind === "resize") {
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
          setCursorStyle(findHitElement(pt) ? "move" : "default");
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
      case "stroke": {
        const pressure = event.pointerType === "pen" ? Math.max(0.05, event.pressure) : 0.5;
        if (event.shiftKey) {
          const end = constrainLineEnd(inter.startPoint, pt);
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
          if (!prev || Math.hypot(pt.x - prev[0], pt.y - prev[1]) >= minStep) {
            inter.element.points.push([pt.x, pt.y, pressure]);
          }
        }
        scheduleOverlay();
        return;
      }
      case "box": {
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
        const end = event.shiftKey ? constrainLineEnd(inter.start, pt) : pt;
        inter.element = { ...inter.element, x2: end.x, y2: end.y };
        scheduleOverlay();
        return;
      }
      case "erase": {
        const radius = Math.max(8, strokeSize * 0.9);
        let added = false;
        for (const el of docRef.current.elements) {
          if (inter.erasedIds.has(el.id)) continue;
          if (segmentHitsElement(el, inter.lastPoint, pt, radius)) {
            inter.erasedIds.add(el.id);
            added = true;
          }
        }
        inter.lastPoint = pt;
        inter.trail.push(pt);
        if (inter.trail.length > 24) inter.trail.shift();
        if (added) setErasingIds(new Set(inter.erasedIds));
        scheduleOverlay();
        return;
      }
      case "move": {
        const dx = pt.x - inter.start.x;
        const dy = pt.y - inter.start.y;
        if (Math.hypot(dx, dy) > 0.5) inter.moved = true;
        const activeIds = new Set(selectedIds);
        const nextElements = inter.baseElements.map((el) =>
          activeIds.has(el.id) ? translateElement(el, dx, dy) : el,
        );
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        return;
      }
      case "resize": {
        const localPt = inter.rotation ? rotatePoint(pt, inter.center, -inter.rotation) : pt;
        const keepAspect = inter.preserveAspect !== event.shiftKey;
        const nextBounds = resizeBoundsByHandle(
          inter.initialBounds,
          inter.handle,
          localPt,
          keepAspect,
        );
        inter.changed = true;
        const activeIds = new Set(selectedIds);
        const nextElements = inter.baseElements.map((el) =>
          activeIds.has(el.id) ? resizeElementInBounds(el, inter.initialBounds, nextBounds) : el,
        );
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        return;
      }
      case "rotate": {
        const curAngle = Math.atan2(pt.y - inter.center.y, pt.x - inter.center.x);
        let nextRot = inter.initialRotation + (curAngle - inter.startPointerAngle);
        if (event.shiftKey) nextRot = snapAngle(nextRot, Math.PI / 12);
        inter.changed = true;
        const nextElements = inter.baseElements.map((el) =>
          el.id === inter.elementId ? { ...el, rotation: nextRot } : el,
        );
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        return;
      }
      case "line-end": {
        inter.changed = true;
        const nextElements = inter.baseElements.map((el) => {
          if (el.id !== inter.elementId || el.kind !== "line") return el;
          const anchor = inter.end === "start" ? { x: el.x2, y: el.y2 } : { x: el.x1, y: el.y1 };
          const target = event.shiftKey ? constrainLineEnd(anchor, pt) : pt;
          return inter.end === "start"
            ? { ...el, x1: target.x, y1: target.y }
            : { ...el, x2: target.x, y2: target.y };
        });
        onPreviewDocument({ ...docRef.current, elements: nextElements });
        return;
      }
      case "marquee": {
        inter.current = pt;
        const box: Bounds = {
          x: Math.min(inter.start.x, pt.x),
          y: Math.min(inter.start.y, pt.y),
          width: Math.abs(pt.x - inter.start.x),
          height: Math.abs(pt.y - inter.start.y),
        };
        const hitIds = docRef.current.elements
          .filter((el) => boundsIntersect(getElementWorldBounds(el), box))
          .map((el) => el.id);
        const merged = inter.additive
          ? [...new Set([...inter.initialSelection, ...hitIds])]
          : hitIds;
        onChangeSelection(merged);
        scheduleOverlay();
      }
    }
  };

  const finishInteraction = (event: PointerEvent<HTMLCanvasElement>) => {
    const inter = interactionRef.current;
    if (!inter || inter.pointerId !== event.pointerId) return;
    interactionRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }

    switch (inter.kind) {
      case "pan":
        setCursorStyle(spacePressed ? "grab" : "default");
        break;
      case "stroke": {
        const pts = inter.element.points;
        // 单点轻点也补一个微偏移点，保证能画出一个干净圆点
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
        if (inter.element.width >= 3 || inter.element.height >= 3) {
          onCommitDocument({
            ...docRef.current,
            elements: [...docRef.current.elements, inter.element],
          });
        }
        break;
      }
      case "line": {
        const len = Math.hypot(
          inter.element.x2 - inter.element.x1,
          inter.element.y2 - inter.element.y1,
        );
        if (len >= 4) {
          onCommitDocument({
            ...docRef.current,
            elements: [...docRef.current.elements, inter.element],
          });
        }
        break;
      }
      case "erase": {
        if (inter.erasedIds.size > 0) {
          const nextElements = docRef.current.elements.filter((el) => !inter.erasedIds.has(el.id));
          onCommitDocument({ ...docRef.current, elements: nextElements });
          onChangeSelection(selectedIds.filter((id) => !inter.erasedIds.has(id)));
        }
        setErasingIds(new Set());
        break;
      }
      case "move":
      case "resize":
      case "rotate":
      case "line-end": {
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
    if (tool !== "select") return;
    const pt = clientToCanvas(event.clientX, event.clientY);
    const hit = findHitElement(pt);
    if (hit?.kind === "text") {
      onSyncTextStyle({ color: hit.color, fontSize: hit.fontSize, pill: hit.pill });
      setTextEditor({
        elementId: hit.id,
        x: hit.x,
        y: hit.y,
        value: hit.text,
      });
      onChangeSelection([hit.id]);
    }
  };

  // 计算内联文字编辑框的屏幕几何位置（颜色、字号与底衬跟随工具栏实时预览）
  const textEditorStyle = useMemo(() => {
    if (!textEditor) return null;
    const pos = canvasToStage({ x: textEditor.x, y: textEditor.y });
    const measured = measureTextBounds({
      x: textEditor.x,
      y: textEditor.y,
      text: textEditor.value || "M",
      fontSize,
      pill: textPill,
    });
    const scaledFont = Math.max(10, fontSize * layout.scale);
    const padX = measured.padX * layout.scale;
    const padY = measured.padY * layout.scale;
    const isLightInk = colorLuminance(color) > 0.62;
    return {
      left: pos.x - padX,
      top: pos.y - padY,
      fontSize: scaledFont,
      lineHeight: scaledFont * TEXT_LINE_HEIGHT_RATIO,
      color,
      paddingLeft: padX,
      paddingRight: padX,
      paddingTop: padY,
      paddingBottom: padY,
      minWidth: Math.max(80, measured.bounds.width * layout.scale + 24),
      minHeight: Math.max(scaledFont * 1.4, measured.bounds.height * layout.scale),
      backgroundColor: textPill
        ? isLightInk
          ? "rgba(20, 20, 22, 0.84)"
          : "rgba(255, 255, 255, 0.9)"
        : "transparent",
    };
  }, [textEditor, canvasToStage, layout.scale, color, fontSize, textPill]);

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
        style={{ cursor: spacePressed ? "grab" : cursorStyle }}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={finishInteraction}
        onPointerCancel={finishInteraction}
        onDoubleClick={handleDoubleClick}
      />

      {textEditor && textEditorStyle && (
        <textarea
          ref={textareaRef}
          value={textEditor.value}
          onChange={(event) =>
            setTextEditor((prev) => (prev ? { ...prev, value: event.target.value } : null))
          }
          onBlur={commitTextEditor}
          onKeyDown={(event) => {
            if (event.nativeEvent.isComposing) return;
            if (event.key === "Escape") {
              event.preventDefault();
              event.stopPropagation();
              commitTextEditor();
            } else if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
              event.preventDefault();
              event.stopPropagation();
              commitTextEditor();
            }
          }}
          rows={Math.max(1, textEditor.value.split("\n").length)}
          style={{
            left: textEditorStyle.left,
            top: textEditorStyle.top,
            fontSize: textEditorStyle.fontSize,
            lineHeight: `${textEditorStyle.lineHeight}px`,
            color: textEditorStyle.color,
            paddingLeft: textEditorStyle.paddingLeft,
            paddingRight: textEditorStyle.paddingRight,
            paddingTop: textEditorStyle.paddingTop,
            paddingBottom: textEditorStyle.paddingBottom,
            minWidth: textEditorStyle.minWidth,
            minHeight: textEditorStyle.minHeight,
            backgroundColor: textEditorStyle.backgroundColor,
          }}
          className={cn(
            "absolute z-30 resize-none overflow-hidden rounded-lg font-medium outline-none ring-1 ring-brand/60",
            !textPill && "bg-transparent",
          )}
        />
      )}
    </div>
  );
}
