// 轻量矢量画板主弹窗：承载快捷键、剪贴板粘贴/拖放图片、Undo/Redo、导出 PNG 与回传。

import { nanoid } from "nanoid";
import { type DragEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SketchOpenRequest } from "@/store/sketch";
import {
  exportDocumentToPng,
  loadHtmlImage,
  rotateElement90CW,
  translateElement,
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
import { SketchCanvas } from "./sketch-canvas";
import { SketchBottomBar, SketchSizeSlider, SketchTopBar } from "./sketch-toolbar";
import {
  ASPECT_DIMENSIONS,
  type AspectPreset,
  type BrushKind,
  type CanvasBackground,
  cloneDocument,
  createEmptyDocument,
  type FillMode,
  fitBackgroundCanvasSize,
  type ImageElement,
  type ShapeKind,
  SKETCH_PALETTE,
  type SketchConfirmMode,
  type SketchDocument,
  type SketchElement,
  type SketchTool,
  type StrokePoint,
  type StrokeStyle,
} from "./types";

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () =>
      typeof reader.result === "string" ? resolve(reader.result) : reject(new Error(file.name));
    reader.onerror = () => reject(new Error(file.name));
    reader.readAsDataURL(file);
  });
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

function buildSketchFilename(defaultName?: string): string {
  const base = defaultName?.trim();
  if (base) {
    return base.toLowerCase().endsWith(".png") ? base : `${base.replace(/\.[^.]+$/, "")}.png`;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  return `sketch-${stamp}.png`;
}

export default function SketchDialog({
  request,
  onClose,
}: {
  request: SketchOpenRequest;
  onClose: () => void;
}) {
  const t = useT();
  const fileInputRef = useRef<HTMLInputElement>(null);
  const imageCacheRef = useRef<Map<string, HTMLImageElement>>(new Map());
  const clipboardRef = useRef<SketchElement[]>([]);
  const [imageRevision, setImageRevision] = useState(0);

  const [history, setHistory] = useState<HistoryState<SketchDocument>>(() =>
    createHistory(
      request.initialDocument ? cloneDocument(request.initialDocument) : createEmptyDocument("1:1"),
    ),
  );
  const doc = history.present;

  const [tool, setTool] = useState<SketchTool>("brush");
  const [brushKind, setBrushKind] = useState<BrushKind>("pen");
  const [shapeKind, setShapeKind] = useState<ShapeKind>("rect");
  const [color, setColor] = useState<string>(SKETCH_PALETTE[0]);
  const [strokeSize, setStrokeSize] = useState<number>(6);
  const [fontSize, setFontSize] = useState<number>(30);
  const [fillMode, setFillMode] = useState<FillMode>("none");
  const [strokeStyle, setStrokeStyle] = useState<StrokeStyle>("solid");
  const [textPill, setTextPill] = useState<boolean>(Boolean(request.backgroundImage));
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [view, setView] = useState({ zoom: 1, panX: 0, panY: 0 });
  const [spacePressed, setSpacePressed] = useState(false);
  const [editingText, setEditingText] = useState(false);
  const [draggingFile, setDraggingFile] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmMode, setConfirmMode] = useState<SketchConfirmMode>(
    request.allowReplace ? "replace" : "append",
  );

  // 有未提交编辑（历史推进过，或者从空白打开后引入了底图）
  const dirty =
    history.past.length > 0 ||
    (!request.initialDocument && !request.backgroundImage && doc.backgroundImage !== null);

  const sliderBaseDocRef = useRef<SketchDocument | null>(null);
  const sliderLatestDocRef = useRef<SketchDocument | null>(null);
  const historyRef = useRef(history);
  historyRef.current = history;

  // 预加载文档内用到的所有图片（底图 + 贴图元素）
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

  // 打开时按需载入外部传入的底图（若无已有 initialDocument）
  useEffect(() => {
    const bg = request.backgroundImage;
    if (!bg || request.initialDocument) return;
    let alive = true;
    void loadHtmlImage(bg.src)
      .then((img) => {
        if (!alive) return;
        imageCacheRef.current.set(bg.src, img);
        const { width, height } = fitBackgroundCanvasSize(img.naturalWidth, img.naturalHeight, 0);
        setHistory(
          createHistory({
            version: 1,
            width,
            height,
            background: "white",
            backgroundImage: {
              src: bg.src,
              naturalWidth: img.naturalWidth,
              naturalHeight: img.naturalHeight,
              rotate: 0,
            },
            elements: [],
          }),
        );
        // 底图标注默认使用高辨识度砖红 + 文字底衬，画第一笔就清晰可见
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
  }, [request.backgroundImage, request.initialDocument, t]);

  // 文档内引用图片变化时确保解码缓存
  useEffect(() => {
    if (doc.backgroundImage) ensureImageLoaded(doc.backgroundImage.src);
    for (const el of doc.elements) {
      if (el.kind === "image") ensureImageLoaded(el.src);
    }
  }, [doc.backgroundImage, doc.elements, ensureImageLoaded]);

  const commitDoc = useCallback((next: SketchDocument, explicitPrev?: SketchDocument) => {
    setConfirmDiscard(false);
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

  /** 执行撤销/重做，并同步裁剪已被撤回元素的失效选区 ID。 */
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

  /** 导入本地或剪贴板图片：空画布无底图时设为底图并适配画布尺寸，否则作为可移动贴图插入。 */
  const importImageFile = useCallback(
    async (file: File) => {
      if (!file.type.startsWith("image/")) return;
      try {
        const src = await readFileAsDataUrl(file);
        const img = await loadHtmlImage(src);
        imageCacheRef.current.set(src, img);
        setImageRevision((n) => n + 1);

        const cur = historyRef.current.present;
        if (!cur.backgroundImage && cur.elements.length === 0) {
          const { width, height } = fitBackgroundCanvasSize(img.naturalWidth, img.naturalHeight, 0);
          commitDoc({
            ...cur,
            width,
            height,
            backgroundImage: {
              src,
              naturalWidth: img.naturalWidth,
              naturalHeight: img.naturalHeight,
              rotate: 0,
            },
          });
          setView({ zoom: 1, panX: 0, panY: 0 });
          setTextPill(true);
          return;
        }
        // 贴图默认缩放到画布 60% 内并居中
        const scale = Math.min(
          (cur.width * 0.6) / Math.max(1, img.naturalWidth),
          (cur.height * 0.6) / Math.max(1, img.naturalHeight),
          1,
        );
        const w = Math.max(40, Math.round(img.naturalWidth * scale));
        const h = Math.max(40, Math.round(img.naturalHeight * scale));
        const el: ImageElement = {
          id: nanoid(),
          kind: "image",
          x: Math.round((cur.width - w) / 2),
          y: Math.round((cur.height - h) / 2),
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
    [commitDoc, t],
  );

  // 当前选中的元素统计与工具栏属性同步
  const selectedElements = useMemo(
    () => doc.elements.filter((el) => selectedIds.includes(el.id)),
    [doc.elements, selectedIds],
  );
  const selectionHasBox = selectedElements.some((el) => el.kind === "box");
  const selectionHasLine = selectedElements.some((el) => el.kind === "line");
  const selectionHasText = selectedElements.some((el) => el.kind === "text");
  const useSelectionStyle = tool === "select" && !editingText && selectedElements.length > 0;

  const activeColor = useMemo(() => {
    if (useSelectionStyle) {
      const colored = selectedElements.find((el) => el.kind !== "image");
      if (colored) return colored.color;
    }
    return color;
  }, [useSelectionStyle, selectedElements, color]);

  const activeFillMode = useMemo(() => {
    if (useSelectionStyle) {
      const box = selectedElements.find((el) => el.kind === "box");
      if (box?.kind === "box") return box.fillMode;
    }
    return fillMode;
  }, [useSelectionStyle, selectedElements, fillMode]);

  const activeStrokeStyle = useMemo(() => {
    if (useSelectionStyle) {
      const stroked = selectedElements.find((el) => el.kind === "box" || el.kind === "line");
      if (stroked && (stroked.kind === "box" || stroked.kind === "line")) {
        return stroked.strokeStyle;
      }
    }
    return strokeStyle;
  }, [useSelectionStyle, selectedElements, strokeStyle]);

  const activeTextPill = useMemo(() => {
    if (useSelectionStyle) {
      const textEl = selectedElements.find((el) => el.kind === "text");
      if (textEl?.kind === "text") return textEl.pill;
    }
    return textPill;
  }, [useSelectionStyle, selectedElements, textPill]);

  const sliderIsText =
    editingText ||
    tool === "text" ||
    (tool === "select" &&
      selectedElements.length > 0 &&
      selectedElements.every((el) => el.kind === "text"));

  const activeSliderValue = useMemo(() => {
    if (editingText) return fontSize;
    if (tool === "select" && selectedElements.length > 0) {
      const first = selectedElements[0];
      if (first.kind === "text") return first.fontSize;
      if (first.kind === "stroke") return Math.round(first.size);
      if (first.kind === "box" || first.kind === "line") return Math.round(first.strokeWidth);
      if (first.kind === "callout") return Math.round((first.radius - 13) / 1.35);
    }
    return sliderIsText ? fontSize : strokeSize;
  }, [editingText, tool, selectedElements, sliderIsText, fontSize, strokeSize]);

  // 颜色变更：同步默认色并立即应用于当前选区（文字内联编辑期仅更新实时样式，提交时一并入栈）
  const handleSelectColor = useCallback(
    (hex: string) => {
      setColor(hex);
      if (tool === "select" && !editingText && selectedIds.length > 0) {
        const active = new Set(selectedIds);
        commitDoc({
          ...doc,
          elements: doc.elements.map((el) => {
            if (!active.has(el.id) || el.kind === "image") return el;
            return { ...el, color: hex };
          }),
        });
      }
    },
    [tool, editingText, selectedIds, doc, commitDoc],
  );

  // 粗细/字号滑块实时变更（用 ref 保存最新预览文档，避免键盘步进或轻点后 commit 读到旧闭包 doc）
  const handleSliderChange = useCallback(
    (next: number) => {
      if (sliderIsText) setFontSize(next);
      else setStrokeSize(next);

      if (tool === "select" && !editingText && selectedIds.length > 0) {
        const cur = sliderLatestDocRef.current ?? historyRef.current.present;
        if (!sliderBaseDocRef.current) sliderBaseDocRef.current = cur;
        const active = new Set(selectedIds);
        const nextDoc: SketchDocument = {
          ...cur,
          elements: cur.elements.map((el) => {
            if (!active.has(el.id)) return el;
            if (el.kind === "text") return { ...el, fontSize: next };
            if (el.kind === "stroke") return { ...el, size: next };
            if (el.kind === "box" || el.kind === "line") return { ...el, strokeWidth: next };
            if (el.kind === "callout") {
              return { ...el, radius: Math.max(14, Math.min(48, 13 + next * 1.35)) };
            }
            return el;
          }),
        };
        sliderLatestDocRef.current = nextDoc;
        previewDoc(nextDoc);
      }
    },
    [sliderIsText, tool, editingText, selectedIds, previewDoc],
  );

  const handleSliderCommit = useCallback(() => {
    if (sliderBaseDocRef.current && sliderLatestDocRef.current) {
      commitDoc(sliderLatestDocRef.current, sliderBaseDocRef.current);
    }
    sliderBaseDocRef.current = null;
    sliderLatestDocRef.current = null;
  }, [commitDoc]);

  const handleSelectFillMode = useCallback(
    (mode: FillMode) => {
      setFillMode(mode);
      if (tool === "select" && !editingText && selectedIds.length > 0) {
        const active = new Set(selectedIds);
        commitDoc({
          ...doc,
          elements: doc.elements.map((el) =>
            active.has(el.id) && el.kind === "box" ? { ...el, fillMode: mode } : el,
          ),
        });
      }
    },
    [tool, editingText, selectedIds, doc, commitDoc],
  );

  const handleSelectStrokeStyle = useCallback(
    (style: StrokeStyle) => {
      setStrokeStyle(style);
      if (tool === "select" && !editingText && selectedIds.length > 0) {
        const active = new Set(selectedIds);
        commitDoc({
          ...doc,
          elements: doc.elements.map((el) =>
            active.has(el.id) && (el.kind === "box" || el.kind === "line")
              ? { ...el, strokeStyle: style }
              : el,
          ),
        });
      }
    },
    [tool, editingText, selectedIds, doc, commitDoc],
  );

  const handleToggleTextPill = useCallback(() => {
    const next = !activeTextPill;
    setTextPill(next);
    if (tool === "select" && !editingText && selectedIds.length > 0) {
      const active = new Set(selectedIds);
      commitDoc({
        ...doc,
        elements: doc.elements.map((el) =>
          active.has(el.id) && el.kind === "text" ? { ...el, pill: next } : el,
        ),
      });
    }
  }, [activeTextPill, tool, editingText, selectedIds, doc, commitDoc]);

  const handleSyncTextStyle = useCallback(
    (style: { color: string; fontSize: number; pill: boolean }) => {
      setColor(style.color);
      setFontSize(style.fontSize);
      setTextPill(style.pill);
    },
    [],
  );

  const deleteSelection = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    commitDoc({
      ...doc,
      elements: doc.elements.filter((el) => !active.has(el.id)),
    });
    setSelectedIds([]);
  }, [selectedIds, doc, commitDoc]);

  const duplicateSelection = useCallback(() => {
    if (selectedIds.length === 0) return;
    const active = new Set(selectedIds);
    const clones: SketchElement[] = [];
    const nextIds: string[] = [];
    for (const el of doc.elements) {
      if (!active.has(el.id)) continue;
      const id = nanoid();
      nextIds.push(id);
      const copy: SketchElement =
        el.kind === "stroke"
          ? { ...el, id, points: el.points.map((p) => [p[0], p[1], p[2]] as StrokePoint) }
          : { ...el, id };
      clones.push(translateElement(copy, 20, 20));
    }
    if (clones.length === 0) return;
    commitDoc({ ...doc, elements: [...doc.elements, ...clones] });
    setSelectedIds(nextIds);
  }, [selectedIds, doc, commitDoc]);

  const reorderSelection = useCallback(
    (direction: "front" | "back") => {
      if (selectedIds.length === 0) return;
      const active = new Set(selectedIds);
      const rest = doc.elements.filter((el) => !active.has(el.id));
      const picked = doc.elements.filter((el) => active.has(el.id));
      commitDoc({
        ...doc,
        elements: direction === "front" ? [...rest, ...picked] : [...picked, ...rest],
      });
    },
    [selectedIds, doc, commitDoc],
  );

  const handleRequestClose = useCallback(() => {
    if (!dirty || confirmDiscard) {
      onClose();
      return;
    }
    setConfirmDiscard(true);
  }, [dirty, confirmDiscard, onClose]);

  const canSubmit = doc.elements.length > 0 || doc.backgroundImage !== null;

  const handleConfirm = useCallback(async () => {
    if (!canSubmit || submitting) return;
    setSubmitting(true);
    try {
      const { blob, dataUrl, base64 } = await exportDocumentToPng(doc, imageCacheRef.current);
      const filename = buildSketchFilename(request.defaultName);
      const file = new File([blob], filename, { type: "image/png" });
      await request.onConfirm({
        file,
        dataUrl,
        base64,
        mediaType: "image/png",
        document: cloneDocument(doc),
        mode: request.allowReplace ? confirmMode : "append",
      });
      onClose();
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    } finally {
      setSubmitting(false);
    }
  }, [canSubmit, submitting, doc, request, confirmMode, onClose, t]);

  const handleCopyPng = useCallback(async () => {
    if (!canSubmit || submitting) return;
    try {
      const { blob } = await exportDocumentToPng(doc, imageCacheRef.current);
      if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
        toast.error(t("sk.copy_unsupported"));
        return;
      }
      await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
      toast.success(t("common.copied"));
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    }
  }, [canSubmit, submitting, doc, t]);

  const handleDownloadPng = useCallback(async () => {
    if (!canSubmit || submitting) return;
    try {
      const { blob } = await exportDocumentToPng(doc, imageCacheRef.current);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = buildSketchFilename(request.defaultName);
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    }
  }, [canSubmit, submitting, doc, request.defaultName, t]);

  // 粘贴图片（画板内随时 Ctrl+V 贴截图）
  useEffect(() => {
    const onPaste = (event: ClipboardEvent) => {
      if (editingText) return;
      const files = [...(event.clipboardData?.files ?? [])].filter((f) =>
        f.type.startsWith("image/"),
      );
      if (files.length > 0) {
        event.preventDefault();
        for (const file of files) void importImageFile(file);
        return;
      }
      // 画板内部粘贴元素
      if (clipboardRef.current.length > 0) {
        event.preventDefault();
        const clones: SketchElement[] = [];
        const nextIds: string[] = [];
        for (const el of clipboardRef.current) {
          const id = nanoid();
          nextIds.push(id);
          const copy: SketchElement =
            el.kind === "stroke"
              ? { ...el, id, points: el.points.map((p) => [p[0], p[1], p[2]] as StrokePoint) }
              : { ...el, id };
          clones.push(translateElement(copy, 24, 24));
        }
        clipboardRef.current = clones;
        commitDoc({ ...doc, elements: [...doc.elements, ...clones] });
        setTool("select");
        setSelectedIds(nextIds);
      }
    };
    window.addEventListener("paste", onPaste);
    return () => window.removeEventListener("paste", onPaste);
  }, [editingText, importImageFile, doc, commitDoc]);

  // 画板内全局快捷键（文字输入期间放行普通按键）
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.isComposing) return;
      if (event.code === "Space" && !editingText) {
        event.preventDefault();
        setSpacePressed(true);
        return;
      }

      const mod = event.ctrlKey || event.metaKey;
      if (mod && event.key === "Enter") {
        event.preventDefault();
        if (!editingText) void handleConfirm();
        return;
      }

      if (editingText) return;

      if (mod && event.key.toLowerCase() === "z") {
        event.preventDefault();
        applyHistoryStep(event.shiftKey ? redoHistory : undoHistory);
        return;
      }
      if (mod && event.key.toLowerCase() === "y") {
        event.preventDefault();
        applyHistoryStep(redoHistory);
        return;
      }
      if (mod && event.key.toLowerCase() === "a") {
        event.preventDefault();
        setTool("select");
        setSelectedIds(doc.elements.map((el) => el.id));
        return;
      }
      if (mod && event.key.toLowerCase() === "c" && selectedIds.length > 0) {
        event.preventDefault();
        const active = new Set(selectedIds);
        clipboardRef.current = doc.elements.filter((el) => active.has(el.id));
        return;
      }
      if (mod && event.key.toLowerCase() === "d" && selectedIds.length > 0) {
        event.preventDefault();
        duplicateSelection();
        return;
      }

      if (mod || event.altKey) return;

      switch (event.key.toLowerCase()) {
        case "v":
          setTool("select");
          return;
        case "p":
          setTool("brush");
          setBrushKind("pen");
          return;
        case "h":
          setTool("brush");
          setBrushKind("highlighter");
          return;
        case "t":
          setTool("text");
          return;
        case "r":
          setTool("shape");
          setShapeKind("rect");
          return;
        case "o":
          setTool("shape");
          setShapeKind("ellipse");
          return;
        case "a":
          setTool("shape");
          setShapeKind("arrow");
          return;
        case "l":
          setTool("shape");
          setShapeKind("line");
          return;
        case "n":
          setTool("shape");
          setShapeKind("callout");
          return;
        case "e":
          setTool("eraser");
          return;
        case "0":
          setView({ zoom: 1, panX: 0, panY: 0 });
          return;
        case "[":
          if (selectedIds.length > 0) reorderSelection("back");
          else handleSliderChange(Math.max(sliderIsText ? 14 : 2, activeSliderValue - 2));
          return;
        case "]":
          if (selectedIds.length > 0) reorderSelection("front");
          else handleSliderChange(Math.min(sliderIsText ? 96 : 40, activeSliderValue + 2));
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
          if (
            event.target instanceof HTMLElement &&
            event.target.getAttribute("role") === "slider"
          ) {
            return;
          }
          if (selectedIds.length === 0) return;
          event.preventDefault();
          const step = event.shiftKey ? 10 : 1;
          const dx = event.key === "ArrowLeft" ? -step : event.key === "ArrowRight" ? step : 0;
          const dy = event.key === "ArrowUp" ? -step : event.key === "ArrowDown" ? step : 0;
          const active = new Set(selectedIds);
          commitDoc({
            ...doc,
            elements: doc.elements.map((el) =>
              active.has(el.id) ? translateElement(el, dx, dy) : el,
            ),
          });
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
    selectedIds,
    activeSliderValue,
    sliderIsText,
    handleConfirm,
    duplicateSelection,
    deleteSelection,
    reorderSelection,
    handleSliderChange,
    applyHistoryStep,
    commitDoc,
  ]);

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    setDraggingFile(false);
    const files = [...event.dataTransfer.files].filter((f) => f.type.startsWith("image/"));
    if (files.length === 0) return;
    event.preventDefault();
    for (const file of files) void importImageFile(file);
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) handleRequestClose();
      }}
    >
      <DialogContent
        showCloseButton={false}
        aria-describedby={undefined}
        onEscapeKeyDown={(event) => {
          event.preventDefault();
          if (editingText) return;
          if (selectedIds.length > 0) {
            setSelectedIds([]);
            return;
          }
          handleRequestClose();
        }}
        onPointerDownOutside={(event) => {
          // 有未提交改动时禁止点遮罩静默丢失画稿
          if (dirty) {
            event.preventDefault();
            setConfirmDiscard(true);
          }
        }}
        className={cn(
          "flex h-[min(90dvh,860px)] w-[min(95vw,1080px)] max-w-none flex-col gap-0 overflow-hidden rounded-2xl border-0 bg-panel p-0 shadow-[var(--elevation-dialog)] sm:max-w-none",
          draggingFile && "ring-2 ring-brand/50",
        )}
      >
        <DialogTitle className="sr-only">{t("sk.title")}</DialogTitle>

        {/* biome-ignore lint/a11y/noStaticElementInteractions: 画板容器承接拖放图片导入 */}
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

          <SketchCanvas
            document={doc}
            tool={tool}
            brushKind={brushKind}
            shapeKind={shapeKind}
            color={color}
            strokeSize={strokeSize}
            fontSize={fontSize}
            fillMode={fillMode}
            strokeStyle={strokeStyle}
            textPill={textPill}
            selectedIds={selectedIds}
            spacePressed={spacePressed}
            view={view}
            imageCache={imageCacheRef.current}
            imageRevision={imageRevision}
            onChangeView={setView}
            onChangeSelection={setSelectedIds}
            onPreviewDocument={previewDoc}
            onCommitDocument={commitDoc}
            onEditingTextChange={setEditingText}
            onSyncTextStyle={handleSyncTextStyle}
          />

          <SketchTopBar
            tool={tool}
            brushKind={brushKind}
            shapeKind={shapeKind}
            fillMode={activeFillMode}
            strokeStyle={activeStrokeStyle}
            textPill={activeTextPill}
            selectionCount={editingText ? 0 : selectedElements.length}
            selectionHasBox={selectionHasBox}
            selectionHasLine={selectionHasLine}
            selectionHasText={selectionHasText}
            canUndo={canUndo(history)}
            canRedo={canRedo(history)}
            hasElements={doc.elements.length > 0}
            hasBackgroundImage={doc.backgroundImage !== null}
            aspect={detectAspect(doc)}
            background={doc.background}
            zoomPercent={Math.round(view.zoom * 100)}
            confirmDiscard={confirmDiscard}
            onRequestClose={handleRequestClose}
            onCancelDiscard={() => setConfirmDiscard(false)}
            onConfirmDiscard={onClose}
            onSelectTool={(nextTool) => {
              setTool(nextTool);
              if (nextTool !== "select") setSelectedIds([]);
            }}
            onSelectBrushKind={setBrushKind}
            onSelectShapeKind={(kind) => {
              setShapeKind(kind);
              setTool("shape");
            }}
            onSelectFillMode={handleSelectFillMode}
            onSelectStrokeStyle={handleSelectStrokeStyle}
            onToggleTextPill={handleToggleTextPill}
            onUndo={() => applyHistoryStep(undoHistory)}
            onRedo={() => applyHistoryStep(redoHistory)}
            onClearElements={() => {
              if (doc.elements.length === 0) return;
              commitDoc({ ...doc, elements: [] });
              setSelectedIds([]);
            }}
            onDuplicateSelection={duplicateSelection}
            onDeleteSelection={deleteSelection}
            onBringToFront={() => reorderSelection("front")}
            onSendToBack={() => reorderSelection("back")}
            onChangeAspect={(preset) => {
              const { width, height } = ASPECT_DIMENSIONS[preset];
              commitDoc({ ...doc, width, height });
              setView({ zoom: 1, panX: 0, panY: 0 });
            }}
            onChangeBackground={(bg: CanvasBackground) => commitDoc({ ...doc, background: bg })}
            onImportImage={() => fileInputRef.current?.click()}
            onRotateBackground={() => {
              if (!doc.backgroundImage) return;
              const nextRotate = ((doc.backgroundImage.rotate + 90) % 360) as 0 | 90 | 180 | 270;
              const { width, height } = fitBackgroundCanvasSize(
                doc.backgroundImage.naturalWidth,
                doc.backgroundImage.naturalHeight,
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
            onResetZoom={() => setView({ zoom: 1, panX: 0, panY: 0 })}
          />

          <SketchSizeSlider
            value={activeSliderValue}
            min={sliderIsText ? 14 : 2}
            max={sliderIsText ? 96 : 40}
            color={activeColor}
            isText={sliderIsText}
            onChange={handleSliderChange}
            onCommit={handleSliderCommit}
          />

          <SketchBottomBar
            color={activeColor}
            canSubmit={canSubmit}
            submitting={submitting}
            allowReplace={Boolean(request.allowReplace)}
            confirmMode={confirmMode}
            onSelectColor={handleSelectColor}
            onChangeConfirmMode={setConfirmMode}
            onCopyPng={() => void handleCopyPng()}
            onDownloadPng={() => void handleDownloadPng()}
            onConfirm={() => void handleConfirm()}
          />
        </div>
      </DialogContent>
    </Dialog>
  );
}
