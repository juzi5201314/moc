// 矢量画板主弹窗：编排全量快捷键、剪贴板粘贴（图片/元素/纯文本/.excalidraw）、
// 本地自动草稿恢复、多格式导出（PNG/SVG/.excalidraw）、属性检查器与右键菜单。

import { nanoid } from "nanoid";
import { type DragEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { FadePresence } from "@/components/common/motion";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { usePrefs } from "@/store/prefs";
import type { SketchOpenRequest } from "@/store/sketch";
import { autoLayoutDocument, compileSketchSource } from "./compiler";
import {
  colorLuminance,
  flipElementInBounds,
  getElementWorldBounds,
  loadHtmlImage,
  rotateElement90CW,
  translateElement,
  unionBounds,
} from "./geometry";
import {
  canRedo,
  canUndo,
  createHistory,
  type HistoryState,
  pushHistory,
  redoHistory,
  replacePresent,
  undoHistory,
} from "./history";
import {
  clearSketchDraft,
  exportDocumentToPng,
  exportDocumentToSvg,
  exportToExcalidrawJson,
  importSketchFromJson,
  loadSketchDraft,
  saveSketchDraft,
} from "./serialization";
import { SketchBottomBar } from "./sketch-bottom-bar";
import {
  type CanvasStageMetrics,
  clampZoom,
  SketchCanvas,
  type SketchCanvasHandle,
} from "./sketch-canvas";
import { SketchContextMenu } from "./sketch-context-menu";
import { SketchInspector } from "./sketch-inspector";
import { SketchShortcutsOverlay } from "./sketch-shortcuts-dialog";
import { SketchTopBar } from "./sketch-topbar";
import {
  type AlignDirection,
  alignElements,
  type DistributeAxis,
  distributeElements,
  syncBoundArrows,
} from "./snapping";
import {
  applyStyleSnapshot,
  canGroupSelection,
  canUngroupSelection,
  expandSelectionWithGroups,
  extractStyleSnapshot,
  groupElements,
  type ReorderDirection,
  reorderElements,
  type StyleSnapshot,
  unbindTextFromBox,
  ungroupElements,
  wrapTextInContainer,
} from "./style-utils";
import { fromWebSketchStyle, type SketchStylePreset } from "./theme";
import {
  type Arrowhead,
  type ArrowType,
  ASPECT_DIMENSIONS,
  type AspectPreset,
  type BrushKind,
  type CanvasBackground,
  type CanvasMode,
  type CornerStyle,
  cloneDocument,
  cloneElement,
  createEmptyDocument,
  type EraserMode,
  type ExportArea,
  type FillMode,
  type FontFamily,
  fitBackgroundCanvasSize,
  type ImageElement,
  isInfiniteCanvas,
  type Point,
  type RedactMode,
  type SelectionMode,
  SKETCH_PALETTE,
  type SketchConfirmMode,
  type SketchDocument,
  type SketchElement,
  type SketchTool,
  type StrokeStyle,
  type TextAlign,
  type TextElement,
  type WheelMode,
} from "./types";

function readImageDataUrl(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () =>
      typeof reader.result === "string" ? resolve(reader.result) : reject(reader.error);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

async function loadBackgroundImage(src: string) {
  // 文件预览地址可能含临时鉴权参数，画板文档和导出文件只保留图片内容。
  if (src.startsWith("/fs/raw?")) {
    const response = await fetch(src);
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    src = await readImageDataUrl(await response.blob());
  }
  return { src, img: await loadHtmlImage(src) };
}

function detectAspect(doc: SketchDocument): AspectPreset | null {
  for (const [preset, dim] of Object.entries(ASPECT_DIMENSIONS) as [
    AspectPreset,
    { width: number; height: number },
  ][]) {
    if (doc.width === dim.width && doc.height === dim.height) return preset;
  }
  return null;
}

function buildSketchFilename(defaultName?: string, ext = "png"): string {
  const base = defaultName?.trim();
  if (base) {
    const stripped = base.replace(/\.[^.]+$/, "");
    return `${stripped}.${ext}`;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  return `sketch-${stamp}.${ext}`;
}

function isEditableInputTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}

/** 深克隆一组元素并重映射内部箭头绑定与编组 ID，确保复制粘贴不断链且独立成组。 */
function cloneSelectionElements(
  source: readonly SketchElement[],
  dx: number,
  dy: number,
): SketchElement[] {
  const idMap = new Map<string, string>();
  const groupMap = new Map<string, string>();
  for (const el of source) {
    idMap.set(el.id, nanoid());
    for (const gid of el.groupIds ?? []) {
      if (!groupMap.has(gid)) groupMap.set(gid, nanoid(10));
    }
  }
  return source.map((el) => {
    const cloned = cloneElement(el);
    cloned.id = idMap.get(el.id) ?? nanoid();
    cloned.locked = false;
    if (cloned.groupIds) {
      cloned.groupIds = cloned.groupIds.map((gid) => groupMap.get(gid) ?? gid);
    }
    if (cloned.kind === "line") {
      if (cloned.startBinding) {
        const mapped = idMap.get(cloned.startBinding.elementId);
        cloned.startBinding = mapped ? { ...cloned.startBinding, elementId: mapped } : null;
      }
      if (cloned.endBinding) {
        const mapped = idMap.get(cloned.endBinding.elementId);
        cloned.endBinding = mapped ? { ...cloned.endBinding, elementId: mapped } : null;
      }
    }
    return translateElement(cloned, dx, dy);
  });
}

export default function SketchDialog({
  open = true,
  request,
  onClose,
}: {
  open?: boolean;
  request: SketchOpenRequest;
  onClose: () => void;
}) {
  const t = useT();
  const hostDark = useIsDark();
  const globalStyle = fromWebSketchStyle(usePrefs((s) => s.sketchStyle));
  const canvasRef = useRef<SketchCanvasHandle>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const jsonInputRef = useRef<HTMLInputElement>(null);
  const imageCacheRef = useRef<Map<string, HTMLImageElement>>(new Map());
  const clipboardRef = useRef<SketchElement[]>([]);
  const copiedStyleRef = useRef<StyleSnapshot | null>(null);
  const [hasCopiedStyle, setHasCopiedStyle] = useState(false);
  const [imageRevision, setImageRevision] = useState(0);

  const defaultCanvasMode: CanvasMode =
    request.initialDocument?.canvasMode ??
    (request.backgroundImage ? "fixed" : (request.defaultCanvasMode ?? "infinite"));
  const draftScope = request.draftScope ?? (defaultCanvasMode === "fixed" ? "playground" : "chat");

  const [history, setHistory] = useState<HistoryState<SketchDocument>>(() => {
    if (request.initialDocument) {
      const cloned = cloneDocument(request.initialDocument);
      if (!cloned.style) cloned.style = globalStyle;
      return createHistory(cloned);
    }
    const empty = createEmptyDocument("1:1", defaultCanvasMode);
    empty.style = globalStyle;
    if (!request.backgroundImage) {
      empty.background = "auto";
    }
    return createHistory(empty);
  });
  const doc = history.present;
  const stylePreset: SketchStylePreset = doc.style ?? globalStyle;
  const [autoLayoutRunning, setAutoLayoutRunning] = useState(false);

  // 空白画布检查可恢复草稿
  const [recoverableDraft, setRecoverableDraft] = useState<{
    savedAt: number;
    document: SketchDocument;
  } | null>(() => {
    if (request.initialDocument || request.backgroundImage) return null;
    return loadSketchDraft(draftScope);
  });

  // 工具与属性状态
  const [tool, setTool] = useState<SketchTool>(() =>
    request.backgroundImage ? "arrow" : "select",
  );
  const [toolLocked, setToolLocked] = useState(false);
  const [brushKind, setBrushKind] = useState<BrushKind>("pen");
  const [color, setColor] = useState<string>(() =>
    request.backgroundImage ? "#c63a24" : hostDark ? "#e4e4e7" : SKETCH_PALETTE[0],
  );
  const [fillColor, setFillColor] = useState<string>("transparent");
  const [recentColors, setRecentColors] = useState<string[]>([]);
  const [strokeSize, setStrokeSize] = useState<number>(4);
  const [fontSize, setFontSize] = useState<number>(24);
  const [fontFamily, setFontFamily] = useState<FontFamily>("sans");
  const [textAlign, setTextAlign] = useState<TextAlign>("left");
  const [fillMode, setFillMode] = useState<FillMode>("none");
  const [strokeStyle, setStrokeStyle] = useState<StrokeStyle>("solid");
  const [cornerStyle, setCornerStyle] = useState<CornerStyle>("round");
  const [arrowType, setArrowType] = useState<ArrowType>("sharp");
  const [startArrowhead, setStartArrowhead] = useState<Arrowhead>("none");
  const [endArrowhead, setEndArrowhead] = useState<Arrowhead>("arrow");
  const [opacity, setOpacity] = useState<number>(1);
  const [textPill, setTextPill] = useState<boolean>(Boolean(request.backgroundImage));
  const [eraserMode, setEraserMode] = useState<EraserMode>("object");
  const [redactMode, setRedactMode] = useState<RedactMode>("pixelate");
  const [redactIntensity, setRedactIntensity] = useState<number>(12);
  const [spotlightShape, setSpotlightShape] = useState<"rect" | "ellipse">("rect");
  const [spotlightDim, setSpotlightDim] = useState<number>(0.58);

  // 画布辅助与视图状态
  const [showGrid, setShowGrid] = useState<boolean>(() => defaultCanvasMode === "infinite");
  const [snapObjects, setSnapObjects] = useState<boolean>(true);
  const [snapGrid, setSnapGrid] = useState<boolean>(false);
  const [arrowBinding, setArrowBinding] = useState<boolean>(true);
  const [selectionMode, setSelectionMode] = useState<SelectionMode>("overlap");
  const [wheelMode, setWheelMode] = useState<WheelMode>("auto");
  const [eyedropperActive, setEyedropperActive] = useState<boolean>(false);
  const [inspectorOpen, setInspectorOpen] = useState<boolean>(() =>
    typeof window !== "undefined" ? window.innerWidth >= 768 : true,
  );
  const [fullscreen, setFullscreen] = useState<boolean>(false);
  const [showMinimap, setShowMinimap] = useState<boolean>(false);
  const [shortcutsOpen, setShortcutsOpen] = useState<boolean>(false);
  const [exportScale, setExportScale] = useState<1 | 2>(1);
  const [exportIncludeBg, setExportIncludeBg] = useState<boolean>(true);
  const [exportArea, setExportArea] = useState<ExportArea>("auto");
  const [metrics, setMetrics] = useState<CanvasStageMetrics | null>(null);

  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [view, setView] = useState({ zoom: 1, panX: 0, panY: 0 });
  const [spacePressed, setSpacePressed] = useState(false);
  const [editingText, setEditingText] = useState(false);
  const [draggingFile, setDraggingFile] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmMode, setConfirmMode] = useState<SketchConfirmMode>(
    request.allowReplace ? "replace" : "append",
  );

  const dirty =
    history.past.length > 0 ||
    (!request.initialDocument && !request.backgroundImage && doc.backgroundImage !== null);

  const sliderBaseDocRef = useRef<SketchDocument | null>(null);
  const sliderLatestDocRef = useRef<SketchDocument | null>(null);
  const historyRef = useRef(history);
  historyRef.current = history;

  // 本地自动草稿防抖保存（仅新建草图流保存，不覆盖显式二次编辑附件）
  useEffect(() => {
    if (request.initialDocument || request.backgroundImage) return;
    if (!dirty) return;
    const timer = window.setTimeout(() => {
      saveSketchDraft(draftScope, doc);
    }, 600);
    return () => window.clearTimeout(timer);
  }, [doc, dirty, draftScope, request.initialDocument, request.backgroundImage]);

  const recordRecentColor = useCallback((hex: string) => {
    const low = hex.toLowerCase();
    if ((SKETCH_PALETTE as readonly string[]).includes(low)) return;
    setRecentColors((prev) => [low, ...prev.filter((c) => c !== low)].slice(0, 6));
  }, []);

  // 预加载图片缓存
  const ensureImageLoaded = useCallback((src: string) => {
    const existing = imageCacheRef.current.get(src);
    if (existing?.complete && existing.naturalWidth > 0) return;
    void loadHtmlImage(src)
      .then((img) => {
        imageCacheRef.current.set(src, img);
        setImageRevision((n) => n + 1);
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    const bg = request.backgroundImage;
    if (!bg || request.initialDocument) return;
    let alive = true;
    void loadBackgroundImage(bg.src)
      .then(({ src, img }) => {
        if (!alive) return;
        imageCacheRef.current.set(src, img);
        const { width, height } = fitBackgroundCanvasSize(img.naturalWidth, img.naturalHeight, 0);
        setHistory(
          createHistory({
            version: 1,
            style: globalStyle,
            canvasMode: "fixed",
            width,
            height,
            background: "white",
            backgroundImage: {
              src,
              naturalWidth: img.naturalWidth,
              naturalHeight: img.naturalHeight,
              rotate: 0,
              crop: null,
            },
            elements: [],
          }),
        );
        setColor("#c63a24");
        setTextPill(true);
        setImageRevision((n) => n + 1);
      })
      .catch(() => {
        if (alive) toast.error(t("sk.load_image_failed"));
      });
    return () => {
      alive = false;
    };
  }, [request.backgroundImage, request.initialDocument, globalStyle, t]);

  // 打开已有矢量草图（例如点击对话卡片「Edit in Sketch」）时，自动将全图适配到画布视口中央
  const didInitialFitRef = useRef(false);
  useEffect(() => {
    if (didInitialFitRef.current) return;
    const initial = request.initialDocument;
    if (!initial || initial.elements.length === 0) return;
    didInitialFitRef.current = true;
    const frame = requestAnimationFrame(() => {
      const all = unionBounds(initial.elements.map(getElementWorldBounds));
      if (all) canvasRef.current?.zoomToBounds(all, 72);
    });
    return () => cancelAnimationFrame(frame);
  }, [request.initialDocument]);

  useEffect(() => {
    if (doc.backgroundImage) ensureImageLoaded(doc.backgroundImage.src);
    for (const el of doc.elements) {
      if (el.kind === "image") ensureImageLoaded(el.src);
    }
  }, [doc.backgroundImage, doc.elements, ensureImageLoaded]);

  const commitDoc = useCallback((next: SketchDocument, explicitPrev?: SketchDocument) => {
    setConfirmDiscard(false);
    setConfirmClear(false);
    setRecoverableDraft(null);
    setHistory((prev) => {
      const updated = explicitPrev
        ? pushHistory(replacePresent(prev, explicitPrev), next)
        : pushHistory(prev, next);
      historyRef.current = updated;
      return updated;
    });
  }, []);

  const previewDoc = useCallback((next: SketchDocument) => {
    setHistory((prev) => {
      const updated = replacePresent(prev, next);
      historyRef.current = updated;
      return updated;
    });
  }, []);

  const applyHistoryStep = useCallback(
    (step: (prev: HistoryState<SketchDocument>) => HistoryState<SketchDocument>) => {
      const prev = historyRef.current;
      const next = step(prev);
      if (next === prev) return;
      historyRef.current = next;
      setHistory(next);
      const validIds = new Set(next.present.elements.map((el) => el.id));
      setSelectedIds((cur) => {
        const filtered = cur.filter((id) => validIds.has(id));
        return filtered.length === cur.length ? cur : filtered;
      });
    },
    [],
  );

  /** 导入图片文件：空白无底图且处于固定画幅或全新空白时设为底图，否则作为可移动贴图插入。 */
  const importImageFile = useCallback(
    async (file: File) => {
      if (!file.type.startsWith("image/")) return;
      try {
        const src = await readImageDataUrl(file);
        const img = await loadHtmlImage(src);
        imageCacheRef.current.set(src, img);
        setImageRevision((n) => n + 1);

        const cur = historyRef.current.present;
        if (!cur.backgroundImage && cur.elements.length === 0) {
          const { width, height } = fitBackgroundCanvasSize(img.naturalWidth, img.naturalHeight, 0);
          commitDoc({
            ...cur,
            canvasMode: "fixed",
            width,
            height,
            background: "white",
            backgroundImage: {
              src,
              naturalWidth: img.naturalWidth,
              naturalHeight: img.naturalHeight,
              rotate: 0,
              crop: null,
            },
          });
          setView({ zoom: 1, panX: 0, panY: 0 });
          setTextPill(true);
          setColor("#c63a24");
          return;
        }

        const viewCenter = metrics
          ? {
              x: metrics.visibleBounds.x + metrics.visibleBounds.width / 2,
              y: metrics.visibleBounds.y + metrics.visibleBounds.height / 2,
            }
          : { x: cur.width / 2, y: cur.height / 2 };
        const maxSide = Math.min(cur.width, cur.height) * 0.6;
        const scale = Math.min(maxSide / Math.max(1, img.naturalWidth, img.naturalHeight), 1);
        const w = Math.max(48, Math.round(img.naturalWidth * scale));
        const h = Math.max(48, Math.round(img.naturalHeight * scale));
        const el: ImageElement = {
          id: nanoid(),
          kind: "image",
          x: Math.round(viewCenter.x - w / 2),
          y: Math.round(viewCenter.y - h / 2),
          width: w,
          height: h,
          src,
          naturalWidth: img.naturalWidth,
          naturalHeight: img.naturalHeight,
          rotation: 0,
          opacity: 1,
        };
        commitDoc({ ...cur, elements: [...cur.elements, el] });
        setTool("select");
        setSelectedIds([el.id]);
      } catch {
        toast.error(t("sk.load_image_failed"));
      }
    },
    [commitDoc, metrics, t],
  );

  /** 导入 `.excalidraw`、`.moc-sketch.json` 或 Agent `SketchSpec` JSON 文件。 */
  const importJsonFile = useCallback(
    async (file: File) => {
      try {
        const text = await file.text();
        let imported: SketchDocument;
        try {
          imported = importSketchFromJson(text);
        } catch {
          const compiled = await compileSketchSource(text, {
            defaultStyle: stylePreset,
            hostDark,
          });
          imported = compiled.document;
        }
        commitDoc(imported);
        setSelectedIds([]);
        setTool("select");
        requestAnimationFrame(() => {
          const all = unionBounds(imported.elements.map(getElementWorldBounds));
          if (all) canvasRef.current?.zoomToBounds(all);
        });
        toast.success(t("sk.import_json_ok"), { position: "bottom-center" });
      } catch {
        toast.error(t("sk.import_json_failed"), { position: "bottom-center" });
      }
    },
    [commitDoc, stylePreset, hostDark, t],
  );

  // 选中元素与实时属性映射
  const selectedElements = useMemo(
    () => doc.elements.filter((el) => selectedIds.includes(el.id)),
    [doc.elements, selectedIds],
  );
  const useSelectionStyle = tool === "select" && !editingText && selectedElements.length > 0;
  const allLocked = selectedElements.length > 0 && selectedElements.every((el) => el.locked);

  const activeColor = useMemo(() => {
    if (useSelectionStyle) {
      const colored = selectedElements.find((el) => "color" in el);
      if (colored && "color" in colored) return colored.color;
    }
    return color;
  }, [useSelectionStyle, selectedElements, color]);

  const activeFillColor = useMemo(() => {
    if (useSelectionStyle) {
      const box = selectedElements.find(
        (el) => el.kind === "box" || el.kind === "frame" || el.kind === "stroke",
      );
      if (box && (box.kind === "box" || box.kind === "frame" || box.kind === "stroke")) {
        return box.fillColor ?? "transparent";
      }
    }
    return fillColor;
  }, [useSelectionStyle, selectedElements, fillColor]);

  const activeFillMode = useMemo(() => {
    if (useSelectionStyle) {
      const box = selectedElements.find((el) => el.kind === "box" || el.kind === "stroke");
      if (box?.kind === "box") return box.fillMode;
      if (box?.kind === "stroke") return box.fillMode ?? "none";
    }
    return fillMode;
  }, [useSelectionStyle, selectedElements, fillMode]);

  const activeStrokeStyle = useMemo(() => {
    if (useSelectionStyle) {
      const s = selectedElements.find(
        (el) => el.kind === "box" || el.kind === "frame" || el.kind === "line",
      );
      if (s && (s.kind === "box" || s.kind === "frame" || s.kind === "line")) return s.strokeStyle;
    }
    return strokeStyle;
  }, [useSelectionStyle, selectedElements, strokeStyle]);

  const activeCornerStyle = useMemo(() => {
    if (useSelectionStyle) {
      const s = selectedElements.find(
        (el) => el.kind === "box" || el.kind === "frame" || el.kind === "spotlight",
      );
      if (s && (s.kind === "box" || s.kind === "frame" || s.kind === "spotlight")) {
        return s.cornerStyle ?? "round";
      }
    }
    return cornerStyle;
  }, [useSelectionStyle, selectedElements, cornerStyle]);

  const activeArrowType = useMemo(() => {
    if (useSelectionStyle) {
      const l = selectedElements.find((el) => el.kind === "line");
      if (l?.kind === "line") return l.arrowType ?? "sharp";
    }
    return arrowType;
  }, [useSelectionStyle, selectedElements, arrowType]);

  const activeStartHead = useMemo(() => {
    if (useSelectionStyle) {
      const l = selectedElements.find((el) => el.kind === "line");
      if (l?.kind === "line") return l.startArrowhead ?? "none";
    }
    return startArrowhead;
  }, [useSelectionStyle, selectedElements, startArrowhead]);

  const activeEndHead = useMemo(() => {
    if (useSelectionStyle) {
      const l = selectedElements.find((el) => el.kind === "line");
      if (l?.kind === "line") return l.endArrowhead ?? (l.shape === "arrow" ? "arrow" : "none");
    }
    return endArrowhead;
  }, [useSelectionStyle, selectedElements, endArrowhead]);

  const activeStrokeSize = useMemo(() => {
    if (useSelectionStyle) {
      const first = selectedElements[0];
      if (first.kind === "stroke") return Math.round(first.size);
      if (first.kind === "box" || first.kind === "frame" || first.kind === "line") {
        return Math.round(first.strokeWidth);
      }
      if (first.kind === "callout") return Math.round((first.radius - 13) / 1.35);
    }
    return strokeSize;
  }, [useSelectionStyle, selectedElements, strokeSize]);

  const activeFontSize = useMemo(() => {
    if (useSelectionStyle) {
      const tEl = selectedElements.find((el) => el.kind === "text");
      if (tEl?.kind === "text") return tEl.fontSize;
      const bEl = selectedElements.find((el) => el.kind === "box" && el.boundText);
      if (bEl?.kind === "box" && bEl.boundText?.fontSize) return bEl.boundText.fontSize;
    }
    return fontSize;
  }, [useSelectionStyle, selectedElements, fontSize]);

  const activeFontFamily = useMemo(() => {
    if (useSelectionStyle) {
      const tEl = selectedElements.find((el) => el.kind === "text");
      if (tEl?.kind === "text") return tEl.fontFamily ?? "sans";
      const bEl = selectedElements.find((el) => el.kind === "box" && el.boundText);
      if (bEl?.kind === "box" && bEl.boundText?.fontFamily) return bEl.boundText.fontFamily;
    }
    return fontFamily;
  }, [useSelectionStyle, selectedElements, fontFamily]);

  const activeTextAlign = useMemo(() => {
    if (useSelectionStyle) {
      const tEl = selectedElements.find((el) => el.kind === "text");
      if (tEl?.kind === "text") return tEl.align ?? "left";
      const bEl = selectedElements.find((el) => el.kind === "box" && el.boundText);
      if (bEl?.kind === "box" && bEl.boundText?.align) return bEl.boundText.align;
    }
    return textAlign;
  }, [useSelectionStyle, selectedElements, textAlign]);

  const activeTextPill = useMemo(() => {
    if (useSelectionStyle) {
      const tEl = selectedElements.find((el) => el.kind === "text");
      if (tEl?.kind === "text") return tEl.pill;
    }
    return textPill;
  }, [useSelectionStyle, selectedElements, textPill]);

  const activeOpacity = useMemo(() => {
    if (useSelectionStyle && selectedElements.length > 0) {
      return selectedElements[0].opacity;
    }
    return opacity;
  }, [useSelectionStyle, selectedElements, opacity]);

  const activeRedactMode = useMemo(() => {
    if (useSelectionStyle) {
      const r = selectedElements.find((el) => el.kind === "redact");
      if (r?.kind === "redact") return r.mode;
    }
    return redactMode;
  }, [useSelectionStyle, selectedElements, redactMode]);

  const activeRedactIntensity = useMemo(() => {
    if (useSelectionStyle) {
      const r = selectedElements.find((el) => el.kind === "redact");
      if (r?.kind === "redact") return r.intensity;
    }
    return redactIntensity;
  }, [useSelectionStyle, selectedElements, redactIntensity]);

  const activeSpotlightDim = useMemo(() => {
    if (useSelectionStyle) {
      const s = selectedElements.find((el) => el.kind === "spotlight");
      if (s?.kind === "spotlight") return s.dimOpacity;
    }
    return spotlightDim;
  }, [useSelectionStyle, selectedElements, spotlightDim]);

  // 通用批量修改选区属性（支持滑块实时预览 + 松手一次入历史栈）
  const mutateSelection = useCallback(
    (updater: (el: SketchElement) => SketchElement, commitNow: boolean) => {
      if (tool !== "select" || editingText || selectedIds.length === 0) return;
      const cur = commitNow
        ? historyRef.current.present
        : (sliderLatestDocRef.current ?? historyRef.current.present);
      if (!commitNow && !sliderBaseDocRef.current) sliderBaseDocRef.current = cur;
      const active = new Set(selectedIds);
      const nextDoc: SketchDocument = {
        ...cur,
        elements: cur.elements.map((el) => (active.has(el.id) && !el.locked ? updater(el) : el)),
      };
      if (commitNow) {
        commitDoc(nextDoc);
      } else {
        sliderLatestDocRef.current = nextDoc;
        previewDoc(nextDoc);
      }
    },
    [tool, editingText, selectedIds, commitDoc, previewDoc],
  );

  const handleSliderCommit = useCallback(() => {
    if (sliderBaseDocRef.current && sliderLatestDocRef.current) {
      commitDoc(sliderLatestDocRef.current, sliderBaseDocRef.current);
    }
    sliderBaseDocRef.current = null;
    sliderLatestDocRef.current = null;
  }, [commitDoc]);

  const handleSelectColor = useCallback(
    (hex: string) => {
      setColor(hex);
      recordRecentColor(hex);
      mutateSelection((el) => ("color" in el ? { ...el, tone: undefined, color: hex } : el), true);
    },
    [mutateSelection, recordRecentColor],
  );

  const handleSelectFillColor = useCallback(
    (hex: string) => {
      setFillColor(hex);
      const nextMode: FillMode =
        hex === "transparent" ? "none" : activeFillMode === "none" ? "solid" : activeFillMode;
      setFillMode(nextMode);
      mutateSelection((el) => {
        if (el.kind === "box") {
          return {
            ...el,
            tone: undefined,
            fillColor: hex === "transparent" ? undefined : hex,
            fillMode:
              hex === "transparent" ? "none" : el.fillMode === "none" ? "solid" : el.fillMode,
          };
        }
        if (el.kind === "frame") {
          return {
            ...el,
            tone: undefined,
            fillColor: hex === "transparent" ? undefined : hex,
          };
        }
        if (el.kind === "stroke") {
          return {
            ...el,
            fillColor: hex === "transparent" ? undefined : hex,
            fillMode:
              hex === "transparent"
                ? "none"
                : el.fillMode === "none" || !el.fillMode
                  ? "solid"
                  : el.fillMode,
          };
        }
        return el;
      }, true);
    },
    [activeFillMode, mutateSelection],
  );

  const handleSelectFillMode = useCallback(
    (mode: FillMode) => {
      setFillMode(mode);
      mutateSelection((el) => {
        if (el.kind === "box") return { ...el, fillMode: mode };
        if (el.kind === "stroke") return { ...el, fillMode: mode };
        return el;
      }, true);
    },
    [mutateSelection],
  );

  const handleChangeStrokeSize = useCallback(
    (val: number, commitNow = false) => {
      setStrokeSize(val);
      mutateSelection((el) => {
        if (el.kind === "stroke") return { ...el, size: val };
        if (el.kind === "box" || el.kind === "frame" || el.kind === "line") {
          return { ...el, strokeWidth: val };
        }
        if (el.kind === "callout")
          return { ...el, radius: Math.max(14, Math.min(48, 13 + val * 1.35)) };
        return el;
      }, commitNow);
    },
    [mutateSelection],
  );

  const handleChangeFontSize = useCallback(
    (val: number, commitNow = false) => {
      setFontSize(val);
      mutateSelection((el) => {
        if (el.kind === "text") return { ...el, fontSize: val };
        if (el.kind === "box" && el.boundText) {
          return { ...el, boundText: { ...el.boundText, fontSize: val } };
        }
        if (el.kind === "line" && el.label) {
          return { ...el, label: { ...el.label, fontSize: val } };
        }
        return el;
      }, commitNow);
    },
    [mutateSelection],
  );

  const handleSelectFontFamily = useCallback(
    (family: FontFamily) => {
      setFontFamily(family);
      mutateSelection((el) => {
        if (el.kind === "text") return { ...el, fontFamily: family };
        if (el.kind === "box" && el.boundText) {
          return { ...el, boundText: { ...el.boundText, fontFamily: family } };
        }
        if (el.kind === "line" && el.label) {
          return { ...el, label: { ...el.label, fontFamily: family } };
        }
        return el;
      }, true);
    },
    [mutateSelection],
  );

  const handleSelectTextAlign = useCallback(
    (align: TextAlign) => {
      setTextAlign(align);
      mutateSelection((el) => {
        if (el.kind === "text") return { ...el, align };
        if (el.kind === "box" && el.boundText) {
          return { ...el, boundText: { ...el.boundText, align } };
        }
        return el;
      }, true);
    },
    [mutateSelection],
  );

  const handleSelectStrokeStyle = useCallback(
    (style: StrokeStyle) => {
      setStrokeStyle(style);
      mutateSelection(
        (el) =>
          el.kind === "box" || el.kind === "frame" || el.kind === "line"
            ? { ...el, strokeStyle: style }
            : el,
        true,
      );
    },
    [mutateSelection],
  );

  const handleSelectCornerStyle = useCallback(
    (style: CornerStyle) => {
      setCornerStyle(style);
      mutateSelection(
        (el) =>
          el.kind === "box" || el.kind === "frame" || el.kind === "spotlight"
            ? { ...el, cornerStyle: style }
            : el,
        true,
      );
    },
    [mutateSelection],
  );

  const handleSelectArrowType = useCallback(
    (nextType: ArrowType) => {
      setArrowType(nextType);
      mutateSelection((el) => (el.kind === "line" ? { ...el, arrowType: nextType } : el), true);
    },
    [mutateSelection],
  );

  const handleSelectStartHead = useCallback(
    (head: Arrowhead) => {
      setStartArrowhead(head);
      mutateSelection((el) => (el.kind === "line" ? { ...el, startArrowhead: head } : el), true);
    },
    [mutateSelection],
  );

  const handleSelectEndHead = useCallback(
    (head: Arrowhead) => {
      setEndArrowhead(head);
      mutateSelection(
        (el) =>
          el.kind === "line"
            ? {
                ...el,
                endArrowhead: head,
                shape:
                  head === "none" && (el.startArrowhead ?? "none") === "none" ? "line" : "arrow",
              }
            : el,
        true,
      );
    },
    [mutateSelection],
  );

  const handleChangeOpacity = useCallback(
    (val: number, commitNow = false) => {
      setOpacity(val);
      mutateSelection((el) => ({ ...el, opacity: val }), commitNow);
    },
    [mutateSelection],
  );

  const handleToggleTextPill = useCallback(() => {
    const next = !activeTextPill;
    setTextPill(next);
    mutateSelection((el) => (el.kind === "text" ? { ...el, pill: next } : el), true);
  }, [activeTextPill, mutateSelection]);

  const handleSelectRedactMode = useCallback(
    (mode: RedactMode) => {
      setRedactMode(mode);
      mutateSelection((el) => (el.kind === "redact" ? { ...el, mode } : el), true);
    },
    [mutateSelection],
  );

  const handleChangeRedactIntensity = useCallback(
    (val: number, commitNow = false) => {
      setRedactIntensity(val);
      mutateSelection((el) => (el.kind === "redact" ? { ...el, intensity: val } : el), commitNow);
    },
    [mutateSelection],
  );

  const handleChangeSpotlightDim = useCallback(
    (val: number, commitNow = false) => {
      setSpotlightDim(val);
      mutateSelection(
        (el) => (el.kind === "spotlight" ? { ...el, dimOpacity: val } : el),
        commitNow,
      );
    },
    [mutateSelection],
  );

  const handleSyncTextStyle = useCallback(
    (style: {
      color: string;
      fontSize: number;
      fontFamily: FontFamily;
      align: TextAlign;
      pill: boolean;
    }) => {
      setColor(style.color);
      setFontSize(style.fontSize);
      setFontFamily(style.fontFamily);
      setTextAlign(style.align);
      setTextPill(style.pill);
    },
    [],
  );

  // 编辑与排版动作
  const deleteSelection = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    const remaining = syncBoundArrows(
      doc.elements.filter((el) => !(active.has(el.id) && !el.locked)),
    );
    if (remaining.length === doc.elements.length) return;
    commitDoc({ ...doc, elements: remaining });
    setSelectedIds(doc.elements.filter((el) => active.has(el.id) && el.locked).map((el) => el.id));
  }, [selectedIds, doc, commitDoc]);

  const copySelection = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    clipboardRef.current = doc.elements.filter((el) => active.has(el.id)).map(cloneElement);
  }, [selectedIds, doc.elements]);

  const cutSelection = useCallback(() => {
    copySelection();
    deleteSelection();
  }, [copySelection, deleteSelection]);

  const pasteInternal = useCallback(() => {
    if (clipboardRef.current.length === 0) return false;
    const clones = cloneSelectionElements(clipboardRef.current, 24, 24);
    clipboardRef.current = clones.map(cloneElement);
    commitDoc({ ...doc, elements: [...doc.elements, ...clones] });
    setTool("select");
    setSelectedIds(clones.map((el) => el.id));
    return true;
  }, [doc, commitDoc]);

  const duplicateSelection = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    const picked = doc.elements.filter((el) => active.has(el.id));
    if (picked.length === 0) return;
    const clones = cloneSelectionElements(picked, 20, 20);
    commitDoc({ ...doc, elements: [...doc.elements, ...clones] });
    setSelectedIds(clones.map((el) => el.id));
  }, [selectedIds, doc, commitDoc]);

  const reorderSelection = useCallback(
    (dir: ReorderDirection) => {
      if (selectedIds.length === 0) return;
      commitDoc({ ...doc, elements: reorderElements(doc.elements, selectedIds, dir) });
    },
    [selectedIds, doc, commitDoc],
  );

  const alignSelection = useCallback(
    (dir: AlignDirection) => {
      if (selectedIds.length < 2) return;
      commitDoc({ ...doc, elements: alignElements(doc.elements, selectedIds, dir) });
    },
    [selectedIds, doc, commitDoc],
  );

  const distributeSelection = useCallback(
    (axis: DistributeAxis) => {
      if (selectedIds.length < 3) return;
      commitDoc({ ...doc, elements: distributeElements(doc.elements, selectedIds, axis) });
    },
    [selectedIds, doc, commitDoc],
  );

  const handleGroup = useCallback(() => {
    const next = groupElements(doc.elements, selectedIds);
    if (next !== doc.elements) commitDoc({ ...doc, elements: next });
  }, [doc, selectedIds, commitDoc]);

  const handleUngroup = useCallback(() => {
    const next = ungroupElements(doc.elements, selectedIds);
    if (next !== doc.elements) commitDoc({ ...doc, elements: next });
  }, [doc, selectedIds, commitDoc]);

  const handleFlip = useCallback(
    (axis: "horizontal" | "vertical") => {
      if (selectedIds.length === 0) return;
      const active = new Set(selectedIds);
      const targets = doc.elements.filter((el) => active.has(el.id) && !el.locked);
      const bounds = unionBounds(targets.map(getElementWorldBounds));
      if (!bounds) return;
      const flipped = doc.elements.map((el) =>
        active.has(el.id) && !el.locked ? flipElementInBounds(el, bounds, axis) : el,
      );
      commitDoc({ ...doc, elements: syncBoundArrows(flipped, active) });
    },
    [selectedIds, doc, commitDoc],
  );

  const handleToggleLock = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    const nextLocked = !allLocked;
    commitDoc({
      ...doc,
      elements: doc.elements.map((el) => (active.has(el.id) ? { ...el, locked: nextLocked } : el)),
    });
  }, [selectedIds, allLocked, doc, commitDoc]);

  const handleCopyStyle = useCallback(() => {
    if (selectedElements.length === 0) return;
    copiedStyleRef.current = extractStyleSnapshot(selectedElements[0]);
    setHasCopiedStyle(true);
    toast.success(t("sk.style_copied"), { position: "bottom-center" });
  }, [selectedElements, t]);

  const handlePasteStyle = useCallback(() => {
    const snap = copiedStyleRef.current;
    if (!snap || selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    commitDoc({
      ...doc,
      elements: doc.elements.map((el) => (active.has(el.id) ? applyStyleSnapshot(el, snap) : el)),
    });
  }, [selectedIds, doc, commitDoc]);

  const handleWrapText = useCallback(() => {
    if (selectedElements.length !== 1 || selectedElements[0].kind !== "text") return;
    const res = wrapTextInContainer(doc.elements, selectedElements[0].id, {
      fillColor: fillColor !== "transparent" ? fillColor : undefined,
      fillMode,
      strokeWidth: strokeSize,
      strokeStyle,
    });
    if (!res) return;
    commitDoc({ ...doc, elements: res.elements });
    setSelectedIds([res.newBoxId]);
  }, [selectedElements, doc, fillColor, fillMode, strokeSize, strokeStyle, commitDoc]);

  const handleUnbindText = useCallback(() => {
    if (selectedElements.length !== 1 || selectedElements[0].kind !== "box") return;
    const res = unbindTextFromBox(doc.elements, selectedElements[0].id);
    if (!res) return;
    commitDoc({ ...doc, elements: res.elements });
    setSelectedIds([res.newTextId]);
  }, [selectedElements, doc, commitDoc]);

  // 视口缩放控制
  const zoomBy = useCallback((factor: number) => {
    setView((prev) => ({ ...prev, zoom: clampZoom(prev.zoom * factor) }));
  }, []);

  const zoomToFit = useCallback(() => {
    const elUnion = unionBounds(doc.elements.map(getElementWorldBounds));
    const target = isInfiniteCanvas(doc)
      ? elUnion
      : doc.backgroundImage
        ? unionBounds([
            { x: 0, y: 0, width: doc.width, height: doc.height },
            ...(elUnion ? [elUnion] : []),
          ])
        : { x: 0, y: 0, width: doc.width, height: doc.height };
    if (target) canvasRef.current?.zoomToBounds(target);
    else setView({ zoom: 1, panX: 0, panY: 0 });
  }, [doc]);

  const zoomToSelection = useCallback(() => {
    const selUnion = unionBounds(selectedElements.map(getElementWorldBounds));
    if (selUnion) canvasRef.current?.zoomToBounds(selUnion, 120);
  }, [selectedElements]);

  // 切换背景时智能翻转黑白描边色，避免深色背景隐形
  const handleChangeBackground = useCallback(
    (bg: CanvasBackground, customHex?: string) => {
      const nextDark =
        bg === "dark" ||
        (bg === "auto" && hostDark) ||
        (customHex ? colorLuminance(customHex) < 0.35 : false);
      if (nextDark && color.toLowerCase() === "#111111") setColor("#ffffff");
      if (!nextDark && (color.toLowerCase() === "#ffffff" || color.toLowerCase() === "#e4e4e7")) {
        setColor("#111111");
      }
      if (bg === "grid") setShowGrid(true);
      commitDoc({
        ...doc,
        background: bg,
        backgroundColor: customHex,
      });
    },
    [color, doc, hostDark, commitDoc],
  );

  const handleChangeStylePreset = useCallback(
    (nextStyle: SketchStylePreset) => {
      commitDoc({ ...doc, style: nextStyle });
    },
    [doc, commitDoc],
  );

  const canAutoLayout = useMemo(
    () => doc.elements.filter((el) => el.kind === "box").length >= 2,
    [doc.elements],
  );

  const handleAutoLayout = useCallback(async () => {
    if (!canAutoLayout || autoLayoutRunning) return;
    setAutoLayoutRunning(true);
    try {
      const laid = await autoLayoutDocument(doc, "LR", hostDark);
      commitDoc(laid);
      requestAnimationFrame(() => {
        const all = unionBounds(laid.elements.map(getElementWorldBounds));
        if (all) canvasRef.current?.zoomToBounds(all, 72);
      });
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    } finally {
      setAutoLayoutRunning(false);
    }
  }, [canAutoLayout, autoLayoutRunning, doc, hostDark, commitDoc, t]);

  // 关闭、提交与多格式导出
  const handleCloseClean = useCallback(() => {
    if (!request.initialDocument && !request.backgroundImage) {
      clearSketchDraft(draftScope);
    }
    onClose();
  }, [draftScope, onClose, request.backgroundImage, request.initialDocument]);

  const handleRequestClose = useCallback(() => {
    if (!dirty || confirmDiscard) {
      handleCloseClean();
      return;
    }
    setConfirmDiscard(true);
  }, [dirty, confirmDiscard, handleCloseClean]);

  const canSubmit = doc.elements.length > 0 || doc.backgroundImage !== null;

  const buildConfirmPayload = useCallback(async () => {
    const docToExport: SketchDocument = { ...doc, style: stylePreset };
    const { blob, dataUrl, base64 } = await exportDocumentToPng(
      docToExport,
      imageCacheRef.current,
      {
        scale: exportScale,
        includeBackground: exportIncludeBg,
        area: exportArea === "selection" && selectedIds.length === 0 ? "auto" : exportArea,
        selectedIds,
        stylePreset,
        hostDark,
      },
    );
    const filename = buildSketchFilename(request.defaultName, "png");
    const file = new File([blob], filename, { type: "image/png" });
    return {
      file,
      dataUrl,
      base64,
      mediaType: "image/png" as const,
      document: cloneDocument(docToExport),
      mode: request.allowReplace ? confirmMode : ("append" as const),
    };
  }, [
    doc,
    stylePreset,
    hostDark,
    exportScale,
    exportIncludeBg,
    exportArea,
    selectedIds,
    request.defaultName,
    request.allowReplace,
    confirmMode,
  ]);

  const handleConfirm = useCallback(async () => {
    if (!canSubmit || submitting) return;
    setSubmitting(true);
    try {
      const payload = await buildConfirmPayload();
      await request.onConfirm(payload);
      handleCloseClean();
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    } finally {
      setSubmitting(false);
    }
  }, [canSubmit, submitting, buildConfirmPayload, request, handleCloseClean, t]);

  const handleSaveVersion = useCallback(async () => {
    if (!request.onSaveVersion || !canSubmit || submitting) return;
    setSubmitting(true);
    try {
      const payload = await buildConfirmPayload();
      await request.onSaveVersion(payload);
    } catch (error) {
      toast.error(t("sk.save_version_failed", { error: String(error) }), {
        position: "bottom-center",
      });
    } finally {
      setSubmitting(false);
    }
  }, [canSubmit, submitting, buildConfirmPayload, request, t]);

  const handleCopyPng = useCallback(
    async (selectionOnly = false) => {
      if (!canSubmit || submitting) return;
      try {
        const { blob } = await exportDocumentToPng(doc, imageCacheRef.current, {
          scale: exportScale,
          includeBackground: exportIncludeBg,
          area: selectionOnly ? "selection" : exportArea,
          selectedIds,
          stylePreset,
          hostDark,
        });
        if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
          toast.error(t("sk.copy_unsupported"));
          return;
        }
        await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
        toast.success(t("common.copied"), { position: "bottom-center" });
      } catch (error) {
        toast.error(t("sk.export_failed", { error: String(error) }));
      }
    },
    [
      canSubmit,
      submitting,
      doc,
      exportScale,
      exportIncludeBg,
      exportArea,
      selectedIds,
      stylePreset,
      hostDark,
      t,
    ],
  );

  const handleDownloadPng = useCallback(async () => {
    if (!canSubmit || submitting) return;
    try {
      const { blob } = await exportDocumentToPng(doc, imageCacheRef.current, {
        scale: exportScale,
        includeBackground: exportIncludeBg,
        area: exportArea,
        selectedIds,
        stylePreset,
        hostDark,
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = buildSketchFilename(request.defaultName, "png");
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    }
  }, [
    canSubmit,
    submitting,
    doc,
    exportScale,
    exportIncludeBg,
    exportArea,
    selectedIds,
    stylePreset,
    hostDark,
    request.defaultName,
    t,
  ]);

  const handleCopySvg = useCallback(
    async (selectionOnly = false) => {
      if (!canSubmit) return;
      try {
        const svg = exportDocumentToSvg(doc, {
          includeBackground: exportIncludeBg,
          area: selectionOnly ? "selection" : exportArea,
          selectedIds,
          stylePreset,
          hostDark,
        });
        await navigator.clipboard.writeText(svg);
        toast.success(t("common.copied"), { position: "bottom-center" });
      } catch (error) {
        toast.error(t("sk.export_failed", { error: String(error) }));
      }
    },
    [canSubmit, doc, exportIncludeBg, exportArea, selectedIds, stylePreset, hostDark, t],
  );

  const handleDownloadSvg = useCallback(() => {
    if (!canSubmit) return;
    const svg = exportDocumentToSvg(doc, {
      includeBackground: exportIncludeBg,
      area: exportArea,
      selectedIds,
      stylePreset,
      hostDark,
    });
    const blob = new Blob([svg], { type: "image/svg+xml;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = buildSketchFilename(request.defaultName, "svg");
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }, [
    canSubmit,
    doc,
    exportIncludeBg,
    exportArea,
    selectedIds,
    stylePreset,
    hostDark,
    request.defaultName,
  ]);

  const handleDownloadExcalidraw = useCallback(() => {
    if (!canSubmit) return;
    const json = exportToExcalidrawJson({ ...doc, style: stylePreset }, { stylePreset, hostDark });
    const blob = new Blob([json], { type: "application/json;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = buildSketchFilename(request.defaultName, "excalidraw");
    a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }, [canSubmit, doc, stylePreset, hostDark, request.defaultName]);

  // 剪贴板粘贴（图片 / 内部元素 / .excalidraw JSON / 纯文本直接生成文字块）
  useEffect(() => {
    if (!open) return;
    const onPaste = (event: ClipboardEvent) => {
      if (editingText || isEditableInputTarget(event.target)) return;
      const files = [...(event.clipboardData?.files ?? [])].filter((f) =>
        f.type.startsWith("image/"),
      );
      if (files.length > 0) {
        event.preventDefault();
        for (const file of files) void importImageFile(file);
        return;
      }

      if (pasteInternal()) {
        event.preventDefault();
        return;
      }

      const rawText = event.clipboardData?.getData("text/plain")?.trim();
      if (!rawText) return;
      event.preventDefault();
      // 若粘贴内容本身是 Excalidraw JSON，直接导入合并
      if (rawText.startsWith("{") && rawText.includes('"excalidraw"')) {
        try {
          const parsed = importSketchFromJson(rawText);
          if (parsed.elements.length > 0) {
            const clones = cloneSelectionElements(parsed.elements, 0, 0);
            commitDoc({ ...doc, elements: [...doc.elements, ...clones] });
            setTool("select");
            setSelectedIds(clones.map((e) => e.id));
            return;
          }
        } catch {
          // 按普通纯文本回退
        }
      }
      const center = metrics
        ? {
            x: metrics.visibleBounds.x + metrics.visibleBounds.width / 2 - 120,
            y: metrics.visibleBounds.y + metrics.visibleBounds.height / 2 - 20,
          }
        : { x: doc.width / 2 - 120, y: doc.height / 2 - 20 };
      const textEl: TextElement = {
        id: nanoid(),
        kind: "text",
        x: Math.round(center.x),
        y: Math.round(center.y),
        text: rawText,
        color,
        fontSize,
        fontFamily,
        align: textAlign,
        pill: textPill,
        width: rawText.length > 48 ? 360 : undefined,
        rotation: 0,
        opacity: 1,
      };
      commitDoc({ ...doc, elements: [...doc.elements, textEl] });
      setTool("select");
      setSelectedIds([textEl.id]);
    };
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, [
    editingText,
    importImageFile,
    pasteInternal,
    commitDoc,
    doc,
    metrics,
    color,
    fontSize,
    fontFamily,
    textAlign,
    textPill,
    open,
  ]);

  // 全量快捷键（自动放行输入态与表单控件）
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if (editingText || isEditableInputTarget(event.target)) return;

      if (event.code === "Space") {
        event.preventDefault();
        setSpacePressed(true);
        return;
      }

      const mod = event.ctrlKey || event.metaKey;
      const key = event.key.toLowerCase();

      if (mod && event.key === "Enter") {
        event.preventDefault();
        void handleConfirm();
        return;
      }

      // 组合键：撤销/重做/全选/剪贴板/编组/锁定/层级/样式/缩放/网格
      if (mod && event.altKey && key === "c") {
        event.preventDefault();
        handleCopyStyle();
        return;
      }
      if (mod && event.altKey && key === "v") {
        event.preventDefault();
        handlePasteStyle();
        return;
      }
      if (mod && key === "z") {
        event.preventDefault();
        applyHistoryStep(event.shiftKey ? redoHistory : undoHistory);
        return;
      }
      if (mod && key === "y") {
        event.preventDefault();
        applyHistoryStep(redoHistory);
        return;
      }
      if (mod && key === "a") {
        event.preventDefault();
        setTool("select");
        setSelectedIds(doc.elements.map((el) => el.id));
        return;
      }
      if (mod && key === "c" && selectedIds.length > 0) {
        event.preventDefault();
        copySelection();
        return;
      }
      if (mod && key === "x" && selectedIds.length > 0) {
        event.preventDefault();
        cutSelection();
        return;
      }
      if (mod && key === "d" && selectedIds.length > 0) {
        event.preventDefault();
        duplicateSelection();
        return;
      }
      if (mod && key === "g") {
        event.preventDefault();
        if (event.shiftKey) handleUngroup();
        else handleGroup();
        return;
      }
      if (mod && event.shiftKey && key === "l") {
        event.preventDefault();
        handleToggleLock();
        return;
      }
      if (mod && (event.key === "=" || event.key === "+")) {
        event.preventDefault();
        zoomBy(1.2);
        return;
      }
      if (mod && event.key === "-") {
        event.preventDefault();
        zoomBy(1 / 1.2);
        return;
      }
      if (mod && event.key === "0") {
        event.preventDefault();
        setView({ zoom: 1, panX: 0, panY: 0 });
        return;
      }
      if (mod && event.key === "'") {
        event.preventDefault();
        setShowGrid((v) => !v);
        return;
      }
      if (mod && event.key === "[") {
        event.preventDefault();
        reorderSelection(event.shiftKey ? "back" : "backward");
        return;
      }
      if (mod && event.key === "]") {
        event.preventDefault();
        reorderSelection(event.shiftKey ? "front" : "forward");
        return;
      }
      if (event.altKey && key === "s") {
        event.preventDefault();
        setSnapObjects((v) => !v);
        return;
      }

      if (mod || event.altKey) return;

      // Shift 组合单键
      if (event.shiftKey) {
        if (event.key === "?" || (event.code === "Slash" && event.shiftKey)) {
          event.preventDefault();
          setShortcutsOpen((v) => !v);
          return;
        }
        if (event.code === "Digit1") {
          event.preventDefault();
          zoomToFit();
          return;
        }
        if (event.code === "Digit2") {
          event.preventDefault();
          zoomToSelection();
          return;
        }
        if (key === "h" && selectedIds.length > 0) {
          event.preventDefault();
          handleFlip("horizontal");
          return;
        }
        if (key === "v" && selectedIds.length > 0) {
          event.preventDefault();
          handleFlip("vertical");
          return;
        }
        if (key === "x") {
          event.preventDefault();
          setTool("draw2shape");
          setSelectedIds([]);
          return;
        }
      }

      if (event.key === "?") {
        event.preventDefault();
        setShortcutsOpen((v) => !v);
        return;
      }

      if (event.key === "Enter" && tool === "select" && selectedIds.length === 1) {
        if (canvasRef.current?.openEditorForSelection()) {
          event.preventDefault();
          return;
        }
      }

      switch (key) {
        case "q":
          setToolLocked((v) => !v);
          return;
        case "h":
          setTool("hand");
          return;
        case "v":
        case "1":
          setTool("select");
          return;
        case "r":
        case "2":
          setTool("rect");
          setSelectedIds([]);
          return;
        case "o":
        case "3":
          setTool("ellipse");
          setSelectedIds([]);
          return;
        case "d":
          setTool("diamond");
          setSelectedIds([]);
          return;
        case "c":
          setTool("cylinder");
          setSelectedIds([]);
          return;
        case "f":
          setTool("frame");
          setSelectedIds([]);
          return;
        case "a":
        case "4":
          setTool("arrow");
          setSelectedIds([]);
          return;
        case "l":
        case "5":
          setTool("line");
          setSelectedIds([]);
          return;
        case "p":
        case "6":
          setTool("brush");
          setBrushKind("pen");
          setSelectedIds([]);
          return;
        case "t":
        case "7":
          setTool("text");
          setSelectedIds([]);
          return;
        case "n":
        case "8":
          setTool("callout");
          setSelectedIds([]);
          return;
        case "9":
          fileInputRef.current?.click();
          return;
        case "e":
        case "0":
          setTool("eraser");
          setSelectedIds([]);
          return;
        case "m":
          setTool("brush");
          setBrushKind("highlighter");
          setSelectedIds([]);
          return;
        case "x":
          setTool("redact");
          setSelectedIds([]);
          return;
        case "s":
          setTool("spotlight");
          setSelectedIds([]);
          return;
        case "b":
          setTool("fill");
          setSelectedIds([]);
          return;
        case "i":
          setEyedropperActive((v) => !v);
          return;
        case "[":
          handleChangeStrokeSize(Math.max(1, activeStrokeSize - 2), true);
          return;
        case "]":
          handleChangeStrokeSize(Math.min(40, activeStrokeSize + 2), true);
          return;
        case "delete":
        case "backspace":
          if (selectedIds.length > 0) {
            event.preventDefault();
            deleteSelection();
          }
          return;
        case "arrowup":
        case "arrowdown":
        case "arrowleft":
        case "arrowright": {
          if (selectedIds.length === 0) return;
          event.preventDefault();
          const step = event.shiftKey ? 10 : 1;
          const dx = event.key === "ArrowLeft" ? -step : event.key === "ArrowRight" ? step : 0;
          const dy = event.key === "ArrowUp" ? -step : event.key === "ArrowDown" ? step : 0;
          const active = new Set(selectedIds);
          const moved = doc.elements.map((el) =>
            active.has(el.id) && !el.locked ? translateElement(el, dx, dy) : el,
          );
          commitDoc({ ...doc, elements: syncBoundArrows(moved, active) });
          return;
        }
      }
    };

    const onKeyUp = (event: KeyboardEvent) => {
      if (event.code === "Space") setSpacePressed(false);
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
    };
  }, [
    editingText,
    doc,
    tool,
    selectedIds,
    activeStrokeSize,
    handleConfirm,
    handleCopyStyle,
    handlePasteStyle,
    applyHistoryStep,
    copySelection,
    cutSelection,
    duplicateSelection,
    handleGroup,
    handleUngroup,
    handleToggleLock,
    zoomBy,
    zoomToFit,
    zoomToSelection,
    reorderSelection,
    handleFlip,
    handleChangeStrokeSize,
    deleteSelection,
    commitDoc,
    open,
  ]);

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    setDraggingFile(false);
    const files = [...event.dataTransfer.files];
    if (files.length === 0) return;
    event.preventDefault();
    for (const file of files) {
      if (file.type.startsWith("image/")) {
        void importImageFile(file);
      } else if (file.name.endsWith(".excalidraw") || file.name.endsWith(".json")) {
        void importJsonFile(file);
      }
    }
  };

  // 右键点击命中元素时自动同步选区
  const handleContextTarget = useCallback(
    (_pt: Point, hitId: string | null) => {
      if (!hitId) {
        if (selectedIds.length > 0) setSelectedIds([]);
        return;
      }
      if (!selectedIds.includes(hitId)) {
        setTool("select");
        setSelectedIds(expandSelectionWithGroups(doc.elements, [hitId]));
      }
    },
    [selectedIds, doc.elements],
  );

  const canGroup = canGroupSelection(doc.elements, selectedIds);
  const canUngroup = canUngroupSelection(doc.elements, selectedIds);
  const canWrapText = selectedElements.length === 1 && selectedElements[0].kind === "text";
  const canUnbindText =
    selectedElements.length === 1 &&
    selectedElements[0].kind === "box" &&
    Boolean(selectedElements[0].boundText?.text.trim());
  const canCropImage =
    selectedElements.length === 1 &&
    selectedElements[0].kind === "image" &&
    !selectedElements[0].locked;

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) handleRequestClose();
      }}
    >
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        onEscapeKeyDown={(event) => {
          event.preventDefault();
          if (shortcutsOpen) {
            setShortcutsOpen(false);
            return;
          }
          if (eyedropperActive) {
            setEyedropperActive(false);
            return;
          }
          if (editingText) return;
          if (confirmClear) {
            setConfirmClear(false);
            return;
          }
          if (selectedIds.length > 0) {
            setSelectedIds([]);
            return;
          }
          if (tool !== "select") {
            setTool("select");
            return;
          }
          handleRequestClose();
        }}
        onPointerDownOutside={(event) => {
          if (dirty) {
            event.preventDefault();
            setConfirmDiscard(true);
          }
        }}
        className={cn(
          "flex max-w-none flex-col gap-0 overflow-hidden rounded-2xl border-0 bg-panel p-0 shadow-[var(--elevation-dialog)] transition-[width,height] duration-150 sm:max-w-none",
          fullscreen ? "h-[96dvh] w-[98vw]" : "h-[min(92dvh,880px)] w-[min(96vw,1220px)]",
          draggingFile && "ring-2 ring-brand/50",
        )}
      >
        <DialogTitle className="sr-only">{t("sk.title")}</DialogTitle>

        {/* biome-ignore lint/a11y/noStaticElementInteractions: 画板容器处理拖放图片与 .excalidraw 导入 */}
        <div
          className="relative size-full flex-1"
          onDragOver={(event) => {
            if (!event.dataTransfer.types.includes("Files")) return;
            event.preventDefault();
            setDraggingFile(true);
          }}
          onDragLeave={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
              setDraggingFile(false);
            }
          }}
          onDrop={handleDrop}
        >
          <input
            ref={fileInputRef}
            type="file"
            accept="image/*"
            hidden
            onChange={(event) => {
              const file = event.target.files?.[0];
              event.target.value = "";
              if (file) void importImageFile(file);
            }}
          />
          <input
            ref={jsonInputRef}
            type="file"
            accept=".excalidraw,.json,application/json"
            hidden
            onChange={(event) => {
              const file = event.target.files?.[0];
              event.target.value = "";
              if (file) void importJsonFile(file);
            }}
          />

          <SketchContextMenu
            selectionCount={selectedIds.length}
            hasClipboard={clipboardRef.current.length > 0}
            hasCopiedStyle={hasCopiedStyle}
            canGroup={canGroup}
            canUngroup={canUngroup}
            allLocked={allLocked}
            canWrapText={canWrapText}
            canUnbindText={canUnbindText}
            canCropImage={canCropImage}
            hasBackgroundImage={doc.backgroundImage !== null}
            hasElements={doc.elements.length > 0}
            showGrid={showGrid}
            snapObjects={snapObjects}
            snapGrid={snapGrid}
            arrowBinding={arrowBinding}
            onCut={cutSelection}
            onCopy={copySelection}
            onPaste={() => void pasteInternal()}
            onDuplicate={duplicateSelection}
            onCopyStyle={handleCopyStyle}
            onPasteStyle={handlePasteStyle}
            onGroup={handleGroup}
            onUngroup={handleUngroup}
            onReorder={reorderSelection}
            onAlign={alignSelection}
            onDistribute={distributeSelection}
            onFlip={handleFlip}
            onToggleLock={handleToggleLock}
            onWrapText={handleWrapText}
            onUnbindText={handleUnbindText}
            onCropImage={() => {
              if (canCropImage) {
                canvasRef.current?.startCrop({
                  kind: "image",
                  elementId: selectedElements[0].id,
                });
              }
            }}
            onCropBackground={() => canvasRef.current?.startCrop({ kind: "background" })}
            onSelectAll={() => {
              setTool("select");
              setSelectedIds(doc.elements.map((el) => el.id));
            }}
            onZoomToFit={zoomToFit}
            onToggleGrid={() => setShowGrid((v) => !v)}
            onToggleSnapObjects={() => setSnapObjects((v) => !v)}
            onToggleSnapGrid={() => setSnapGrid((v) => !v)}
            onToggleArrowBinding={() => setArrowBinding((v) => !v)}
            onCopyAsPng={(selOnly) => void handleCopyPng(selOnly)}
            onCopyAsSvg={(selOnly) => void handleCopySvg(selOnly)}
            onDelete={deleteSelection}
            onRequestClear={() => setConfirmClear(true)}
          >
            <div className="size-full">
              <SketchCanvas
                ref={canvasRef}
                document={doc}
                stylePreset={stylePreset}
                hostDark={hostDark}
                tool={tool}
                toolLocked={toolLocked}
                brushKind={brushKind}
                color={activeColor}
                fillColor={activeFillColor}
                strokeSize={activeStrokeSize}
                fontSize={activeFontSize}
                fontFamily={activeFontFamily}
                textAlign={activeTextAlign}
                fillMode={activeFillMode}
                strokeStyle={activeStrokeStyle}
                cornerStyle={activeCornerStyle}
                arrowType={activeArrowType}
                startArrowhead={activeStartHead}
                endArrowhead={activeEndHead}
                opacity={activeOpacity}
                textPill={activeTextPill}
                eraserMode={eraserMode}
                redactMode={activeRedactMode}
                redactIntensity={activeRedactIntensity}
                spotlightShape={spotlightShape}
                spotlightDim={activeSpotlightDim}
                showGrid={showGrid}
                snapObjects={snapObjects}
                snapGrid={snapGrid}
                arrowBinding={arrowBinding}
                selectionMode={selectionMode}
                wheelMode={wheelMode}
                eyedropperActive={eyedropperActive}
                selectedIds={selectedIds}
                spacePressed={spacePressed}
                view={view}
                imageCache={imageCacheRef.current}
                imageRevision={imageRevision}
                onChangeView={setView}
                onChangeSelection={setSelectedIds}
                onPreviewDocument={previewDoc}
                onCommitDocument={commitDoc}
                onAutoSwitchToSelect={() => setTool("select")}
                onEditingTextChange={setEditingText}
                onSyncTextStyle={handleSyncTextStyle}
                onPickEyedropperColor={(hex) => {
                  setEyedropperActive(false);
                  handleSelectColor(hex);
                  toast.success(hex.toUpperCase(), { position: "bottom-center" });
                }}
                onMetricsChange={setMetrics}
                onContextTarget={handleContextTarget}
              />
            </div>
          </SketchContextMenu>

          <SketchTopBar
            tool={tool}
            toolLocked={toolLocked}
            brushKind={brushKind}
            stylePreset={stylePreset}
            canAutoLayout={canAutoLayout}
            autoLayoutRunning={autoLayoutRunning}
            canvasMode={doc.canvasMode ?? "fixed"}
            docWidth={doc.width}
            docHeight={doc.height}
            canUndo={canUndo(history)}
            canRedo={canRedo(history)}
            hasElements={doc.elements.length > 0}
            hasBackgroundImage={doc.backgroundImage !== null}
            aspect={detectAspect(doc)}
            background={doc.background}
            backgroundColor={doc.backgroundColor}
            showGrid={showGrid}
            snapObjects={snapObjects}
            snapGrid={snapGrid}
            arrowBinding={arrowBinding}
            selectionMode={selectionMode}
            wheelMode={wheelMode}
            fullscreen={fullscreen}
            confirmDiscard={confirmDiscard}
            confirmClear={confirmClear}
            recoverableDraftTime={recoverableDraft?.savedAt ?? null}
            onRequestClose={handleRequestClose}
            onCancelDiscard={() => setConfirmDiscard(false)}
            onConfirmDiscard={handleCloseClean}
            onCancelClear={() => setConfirmClear(false)}
            onConfirmClear={() => {
              commitDoc({ ...doc, elements: [] });
              setSelectedIds([]);
              setConfirmClear(false);
            }}
            onRestoreDraft={() => {
              if (!recoverableDraft) return;
              commitDoc(cloneDocument(recoverableDraft.document));
              setRecoverableDraft(null);
            }}
            onDismissDraft={() => {
              clearSketchDraft(draftScope);
              setRecoverableDraft(null);
            }}
            onSelectTool={(nextTool) => {
              setEyedropperActive(false);
              setTool(nextTool);
              if (nextTool === "brush") setBrushKind("pen");
              if (nextTool !== "select") setSelectedIds([]);
            }}
            onToggleToolLock={() => setToolLocked((v) => !v)}
            onSelectHighlighter={() => {
              setEyedropperActive(false);
              setTool("brush");
              setBrushKind("highlighter");
              setSelectedIds([]);
            }}
            onChangeStylePreset={handleChangeStylePreset}
            onAutoLayout={() => void handleAutoLayout()}
            onUndo={() => applyHistoryStep(undoHistory)}
            onRedo={() => applyHistoryStep(redoHistory)}
            onRequestClearElements={() => {
              if (doc.elements.length === 0) return;
              setConfirmClear(true);
            }}
            onToggleFullscreen={() => setFullscreen((v) => !v)}
            onChangeCanvasMode={(mode) => {
              commitDoc({ ...doc, canvasMode: mode });
              if (mode === "infinite") setShowGrid(true);
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
            onChangeAspect={(preset) => {
              const { width, height } = ASPECT_DIMENSIONS[preset];
              commitDoc({ ...doc, canvasMode: "fixed", width, height });
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
            onChangeCustomSize={(width, height) => {
              commitDoc({ ...doc, canvasMode: "fixed", width, height });
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
            onChangeBackground={handleChangeBackground}
            onToggleShowGrid={() => setShowGrid((v) => !v)}
            onToggleSnapObjects={() => setSnapObjects((v) => !v)}
            onToggleSnapGrid={() => setSnapGrid((v) => !v)}
            onToggleArrowBinding={() => setArrowBinding((v) => !v)}
            onChangeSelectionMode={setSelectionMode}
            onChangeWheelMode={setWheelMode}
            onImportImage={() => fileInputRef.current?.click()}
            onImportJson={() => jsonInputRef.current?.click()}
            onCropBackground={() => canvasRef.current?.startCrop({ kind: "background" })}
            onRotateBackground={() => {
              if (!doc.backgroundImage) return;
              const nextRotate = ((doc.backgroundImage.rotate + 90) % 360) as 0 | 90 | 180 | 270;
              const { width, height } = fitBackgroundCanvasSize(
                doc.backgroundImage.crop?.width ?? doc.backgroundImage.naturalWidth,
                doc.backgroundImage.crop?.height ?? doc.backgroundImage.naturalHeight,
                nextRotate,
              );
              commitDoc({
                ...doc,
                width,
                height,
                backgroundImage: { ...doc.backgroundImage, rotate: nextRotate },
                elements: doc.elements.map((el) => rotateElement90CW(el, doc.height)),
              });
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
            onClearBackground={() => {
              if (!doc.backgroundImage) return;
              const { width, height } = ASPECT_DIMENSIONS["1:1"];
              commitDoc({ ...doc, width, height, backgroundImage: null });
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
          />

          <SketchInspector
            open={inspectorOpen}
            onToggleOpen={() => setInspectorOpen((v) => !v)}
            tool={tool}
            brushKind={brushKind}
            selectedElements={selectedElements}
            color={activeColor}
            fillColor={activeFillColor}
            recentColors={recentColors}
            strokeSize={activeStrokeSize}
            fontSize={activeFontSize}
            fontFamily={activeFontFamily}
            textAlign={activeTextAlign}
            fillMode={activeFillMode}
            strokeStyle={activeStrokeStyle}
            cornerStyle={activeCornerStyle}
            arrowType={activeArrowType}
            startArrowhead={activeStartHead}
            endArrowhead={activeEndHead}
            opacity={activeOpacity}
            textPill={activeTextPill}
            eraserMode={eraserMode}
            redactMode={activeRedactMode}
            redactIntensity={activeRedactIntensity}
            spotlightShape={spotlightShape}
            spotlightDim={activeSpotlightDim}
            eyedropperActive={eyedropperActive}
            hasCopiedStyle={hasCopiedStyle}
            canGroup={canGroup}
            canUngroup={canUngroup}
            onSelectColor={handleSelectColor}
            onSelectFillColor={handleSelectFillColor}
            onToggleEyedropper={() => setEyedropperActive((v) => !v)}
            onSelectBrushKind={setBrushKind}
            onChangeStrokeSize={handleChangeStrokeSize}
            onCommitSlider={handleSliderCommit}
            onChangeFontSize={handleChangeFontSize}
            onSelectFontFamily={handleSelectFontFamily}
            onSelectTextAlign={handleSelectTextAlign}
            onSelectFillMode={handleSelectFillMode}
            onSelectStrokeStyle={handleSelectStrokeStyle}
            onSelectCornerStyle={handleSelectCornerStyle}
            onSelectArrowType={handleSelectArrowType}
            onSelectStartArrowhead={handleSelectStartHead}
            onSelectEndArrowhead={handleSelectEndHead}
            onChangeOpacity={handleChangeOpacity}
            onToggleTextPill={handleToggleTextPill}
            onSelectEraserMode={setEraserMode}
            onSelectRedactMode={handleSelectRedactMode}
            onChangeRedactIntensity={handleChangeRedactIntensity}
            onSelectSpotlightShape={setSpotlightShape}
            onChangeSpotlightDim={handleChangeSpotlightDim}
            onReorder={reorderSelection}
            onAlign={alignSelection}
            onDistribute={distributeSelection}
            onGroup={handleGroup}
            onUngroup={handleUngroup}
            onFlip={handleFlip}
            onToggleLock={handleToggleLock}
            onCopyStyle={handleCopyStyle}
            onPasteStyle={handlePasteStyle}
            onWrapText={handleWrapText}
            onUnbindText={handleUnbindText}
            onCropImage={() => {
              if (canCropImage) {
                canvasRef.current?.startCrop({ kind: "image", elementId: selectedElements[0].id });
              }
            }}
            onDuplicate={duplicateSelection}
            onDelete={deleteSelection}
          />

          <SketchBottomBar
            document={doc}
            metrics={metrics}
            zoomPercent={Math.round(view.zoom * 100)}
            hasSelection={selectedIds.length > 0}
            canSubmit={canSubmit}
            submitting={submitting}
            allowReplace={Boolean(request.allowReplace)}
            confirmMode={confirmMode}
            canSaveVersion={Boolean(request.onSaveVersion)}
            hasSourceUri={Boolean(request.sourceUri)}
            showMinimap={showMinimap}
            exportScale={exportScale}
            exportIncludeBg={exportIncludeBg}
            exportArea={exportArea}
            onZoomIn={() => zoomBy(1.2)}
            onZoomOut={() => zoomBy(1 / 1.2)}
            onResetZoom={() => setView({ zoom: 1, panX: 0, panY: 0 })}
            onZoomToFit={zoomToFit}
            onZoomToSelection={zoomToSelection}
            onToggleMinimap={() => setShowMinimap((v) => !v)}
            onCenterPoint={(pt) => canvasRef.current?.centerOnPoint(pt)}
            onChangeExportScale={setExportScale}
            onToggleExportBg={() => setExportIncludeBg((v) => !v)}
            onChangeExportArea={setExportArea}
            onCopyPng={() => void handleCopyPng(false)}
            onDownloadPng={() => void handleDownloadPng()}
            onCopySvg={() => void handleCopySvg(false)}
            onDownloadSvg={handleDownloadSvg}
            onDownloadExcalidraw={handleDownloadExcalidraw}
            onOpenShortcuts={() => setShortcutsOpen(true)}
            onChangeConfirmMode={setConfirmMode}
            onSaveVersion={request.onSaveVersion ? () => void handleSaveVersion() : undefined}
            onConfirm={() => void handleConfirm()}
          />

          <FadePresence
            show={shortcutsOpen}
            duration={0.18}
            exitDuration={0.14}
            className="absolute inset-0 z-40"
          >
            <SketchShortcutsOverlay onClose={() => setShortcutsOpen(false)} />
          </FadePresence>
        </div>
      </DialogContent>
    </Dialog>
  );
}
