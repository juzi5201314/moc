// 基于 Excalidraw 的矢量画板主弹窗：
// 复用 Excalidraw 原生画布交互（图形/箭头/正交折线/手绘/文字/贴图无损裁剪/素材库/快捷键），
// 集成 moc 的底图标注、Image Playground 固定比例画幅、一键 ELK 重排、版本保存与本地草稿恢复。

import { Excalidraw, getSceneVersion, MainMenu, restoreElements } from "@excalidraw/excalidraw";
import type {
  AppState,
  BinaryFiles,
  ExcalidrawImperativeAPI,
  UIOptions,
} from "@excalidraw/excalidraw/types";
import {
  CheckIcon,
  DownloadIcon,
  LayoutGridIcon,
  Maximize2Icon,
  Minimize2Icon,
  SaveIcon,
  XIcon,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { FadePresence } from "@/components/common/motion";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { downloadBlob } from "@/lib/download";
import { useI18n, useT } from "@/lib/i18n";
import { slugifySketchName } from "@/lib/sketch-uri";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { usePrefs } from "@/store/prefs";
import type { SketchOpenRequest } from "@/store/sketch";
import { clearSketchDraft, loadSketchDraft, saveSketchDraft } from "./codec";
import { autoLayoutDocument } from "./compiler";
import { exportDocumentToFullExcalidrawJson, exportDocumentToPng } from "./excalidraw-runtime";
import { createBackgroundImageDocument, hydrateDocumentFiles } from "./image-files";
import { fromWebSketchStyle, stylePresetDefaults } from "./theme";
import {
  ASPECT_DIMENSIONS,
  type AspectPreset,
  CANVAS_FRAME_ID,
  cloneDocument,
  createCanvasFrameElement,
  createEmptyDocument,
  hasBackgroundImageElement,
  hasDrawableContent,
  isDarkHexColor,
  type SketchConfirmMode,
  type SketchDocument,
  type SketchElement,
  type SketchFileEntry,
} from "./types";

const ASPECT_OPTIONS: readonly AspectPreset[] = ["1:1", "4:3", "16:9", "3:4", "9:16"];

function buildSketchFilename(defaultName?: string, ext = "png"): string {
  const base = defaultName?.trim();
  if (base) {
    const stripped = base.replace(/\.[^.]+$/, "");
    return `${stripped}.${ext}`;
  }
  const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
  return `sketch-${stamp}.${ext}`;
}

function detectAspectFromDoc(doc: SketchDocument): AspectPreset {
  const frame = doc.elements.find(
    (el) => el && el.isDeleted !== true && el.type === "frame" && el.id === CANVAS_FRAME_ID,
  );
  const saved = frame?.customData?.aspect;
  if (typeof saved === "string" && (ASPECT_OPTIONS as readonly string[]).includes(saved)) {
    return saved as AspectPreset;
  }
  if (frame && typeof frame.width === "number" && typeof frame.height === "number") {
    for (const preset of ASPECT_OPTIONS) {
      const dim = ASPECT_DIMENSIONS[preset];
      if (Math.round(frame.width) === dim.width && Math.round(frame.height) === dim.height) {
        return preset;
      }
    }
  }
  return "1:1";
}

function toBinaryFiles(files: Record<string, SketchFileEntry> | undefined): BinaryFiles {
  const out: BinaryFiles = {};
  if (!files) return out;
  for (const [id, entry] of Object.entries(files)) {
    if (!entry?.dataURL) continue;
    out[id as keyof BinaryFiles] = {
      id: (entry.id || id) as never,
      mimeType: (entry.mimeType || "image/png") as never,
      dataURL: entry.dataURL as never,
      created: entry.created ?? Date.now(),
    };
  }
  return out;
}

const EXCALIDRAW_UI_OPTIONS: Partial<UIOptions> = {
  canvasActions: {
    loadScene: true,
    saveToActiveFile: false,
    export: { saveFileToDisk: true },
    saveAsImage: true,
    clearCanvas: true,
    changeViewBackgroundColor: true,
    toggleTheme: true,
  },
  tools: {
    image: true,
  },
};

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
  const { locale } = useI18n();
  const hostDark = useIsDark();
  const globalStyle = fromWebSketchStyle(usePrefs((s) => s.sketchStyle));

  const apiRef = useRef<ExcalidrawImperativeAPI | null>(null);
  const fileRefsMapRef = useRef<Map<string, string>>(new Map());
  const initialVersionRef = useRef<number | null>(null);
  const draftTimerRef = useRef<number | null>(null);

  const isFixedCanvas =
    request.defaultCanvasMode === "fixed" && !request.backgroundImage && !request.initialDocument;
  const draftScope = request.draftScope ?? (isFixedCanvas ? "playground" : "chat");
  const isNewBlankFlow = !request.initialDocument && !request.backgroundImage;

  const [readyDoc, setReadyDoc] = useState<SketchDocument | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [hasBgImage, setHasBgImage] = useState<boolean>(() =>
    Boolean(
      request.backgroundImage ||
        (request.initialDocument && hasBackgroundImageElement(request.initialDocument)),
    ),
  );
  const [themeOverride, setThemeOverride] = useState<"light" | "dark" | null>(null);
  const [aspect, setAspect] = useState<AspectPreset>(() =>
    request.initialDocument ? detectAspectFromDoc(request.initialDocument) : "1:1",
  );
  const [dirty, setDirty] = useState(false);
  const [canSubmit, setCanSubmit] = useState<boolean>(() =>
    Boolean(
      request.backgroundImage ||
        (request.initialDocument && hasDrawableContent(request.initialDocument)),
    ),
  );
  const [canAutoLayout, setCanAutoLayout] = useState(false);
  const [autoLayoutRunning, setAutoLayoutRunning] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [confirmMode, setConfirmMode] = useState<SketchConfirmMode>(
    request.allowReplace ? "replace" : "append",
  );
  const [recoverableDraft, setRecoverableDraft] = useState<{
    savedAt: number;
    document: SketchDocument;
  } | null>(() => (isNewBlankFlow ? loadSketchDraft(draftScope) : null));

  const explicitDarkDoc = !hasBgImage && isDarkHexColor(readyDoc?.appState?.viewBackgroundColor);
  const effectiveTheme: "light" | "dark" =
    themeOverride ??
    (hasBgImage || isFixedCanvas
      ? "light"
      : explicitDarkDoc
        ? "dark"
        : hostDark
          ? "dark"
          : "light");

  // 异步水合初始文档或底图，保证 Excalidraw 首次挂载即拥有完整场景与图片缓存
  useEffect(() => {
    let cancelled = false;
    fileRefsMapRef.current.clear();

    const recordRefs = (doc: SketchDocument) => {
      if (!doc.files) return;
      for (const [id, entry] of Object.entries(doc.files)) {
        if (entry?.ref) fileRefsMapRef.current.set(id, entry.ref);
      }
    };

    const prepare = async () => {
      try {
        if (request.initialDocument) {
          const cloned = cloneDocument(request.initialDocument);
          recordRefs(cloned);
          const { document: hydrated, warning } = await hydrateDocumentFiles(
            cloned,
            request.sessionId,
          );
          if (cancelled) return;
          recordRefs(hydrated);
          if (warning) toast.error(warning);
          setHasBgImage(hasBackgroundImageElement(hydrated));
          setAspect(detectAspectFromDoc(hydrated));
          setReadyDoc(hydrated);
          return;
        }
        if (request.backgroundImage) {
          const { document: bgDoc } = await createBackgroundImageDocument(
            request.backgroundImage.src,
            {
              sessionId: request.sessionId,
              title: request.title ?? request.backgroundImage.name,
              style: globalStyle,
            },
          );
          if (cancelled) return;
          recordRefs(bgDoc);
          setHasBgImage(true);
          setReadyDoc(bgDoc);
          return;
        }
        const empty = createEmptyDocument("1:1", isFixedCanvas ? "fixed" : "infinite", globalStyle);
        if (!cancelled) {
          setHasBgImage(false);
          setReadyDoc(empty);
        }
      } catch {
        if (!cancelled) {
          setLoadError(t("sk.load_image_failed"));
          toast.error(t("sk.load_image_failed"));
          setReadyDoc(
            createEmptyDocument("1:1", isFixedCanvas ? "fixed" : "infinite", globalStyle),
          );
        }
      }
    };

    void prepare();
    return () => {
      cancelled = true;
    };
  }, [request, globalStyle, isFixedCanvas, t]);

  useEffect(() => {
    return () => {
      if (draftTimerRef.current !== null) window.clearTimeout(draftTimerRef.current);
    };
  }, []);

  /** 从当前 Excalidraw 实例快照构造完整 SketchDocument（保留已记录的图片持久 `ref`）。 */
  const snapshotDocument = useCallback((): SketchDocument => {
    const api = apiRef.current;
    const rawElements = api ? api.getSceneElements() : (readyDoc?.elements ?? []);
    const activeElements = (rawElements as unknown as SketchElement[]).filter(
      (el) => el && el.isDeleted !== true,
    );
    const appState = api?.getAppState();
    const rawFiles = api?.getFiles() ?? {};
    const files: Record<string, SketchFileEntry> = {};

    for (const [id, entry] of Object.entries(rawFiles)) {
      if (!entry) continue;
      const persistedRef = fileRefsMapRef.current.get(id);
      files[id] = {
        id: entry.id || id,
        mimeType: entry.mimeType || "image/png",
        dataURL: entry.dataURL,
        ...(persistedRef ? { ref: persistedRef } : {}),
        created: entry.created,
      };
    }

    const hasCanvasFrame = activeElements.some(
      (el) => el.type === "frame" && el.id === CANVAS_FRAME_ID,
    );
    const style = readyDoc?.style ?? globalStyle;

    return {
      type: "excalidraw",
      version: 2,
      source: "moc-sketch",
      ...(request.title || readyDoc?.title ? { title: request.title ?? readyDoc?.title } : {}),
      style,
      ...(hasCanvasFrame ? { canvasFrameId: CANVAS_FRAME_ID } : {}),
      elements: activeElements.map((el) => structuredClone(el)),
      appState: {
        viewBackgroundColor:
          appState?.viewBackgroundColor ?? readyDoc?.appState?.viewBackgroundColor ?? "transparent",
        gridSize: appState?.gridSize ?? null,
      },
      files,
    };
  }, [readyDoc, request.title, globalStyle]);

  const initialData = useMemo(() => {
    if (!readyDoc) return null;
    const { roughness, fontFamily } = stylePresetDefaults(readyDoc.style ?? globalStyle);
    const restored = restoreElements(readyDoc.elements as never, null);
    const rawBg = readyDoc.appState?.viewBackgroundColor;
    const bgHex = rawBg && rawBg !== "transparent" && !isDarkHexColor(rawBg) ? rawBg : "#ffffff";
    return {
      elements: restored,
      files: toBinaryFiles(readyDoc.files),
      appState: {
        viewBackgroundColor: bgHex,
        gridSize: readyDoc.appState?.gridSize ?? undefined,
        currentItemRoughness: roughness,
        currentItemFontFamily: fontFamily,
        currentItemStrokeColor: hasBgImage ? "#be123c" : "#1e1e1e",
      },
      scrollToContent: restored.length > 0,
    };
  }, [readyDoc, globalStyle, hasBgImage]);

  const handleApiReady = useCallback(
    (api: ExcalidrawImperativeAPI) => {
      apiRef.current = api;
      // 首次挂载后若已有内容则居中适配；带底图标注时默认切到箭头工具方便立即圈画
      requestAnimationFrame(() => {
        const els = api.getSceneElements();
        if (els.length > 0) {
          api.scrollToContent(els, { fitToContent: true, animate: false });
        }
        if (request.backgroundImage) {
          api.setActiveTool({ type: "arrow" });
        }
        initialVersionRef.current = getSceneVersion(els);
      });
    },
    [request.backgroundImage],
  );

  const handleChange = useCallback(
    (elements: readonly Record<string, unknown>[], _appState: AppState, _files: BinaryFiles) => {
      const version = getSceneVersion(elements as never);
      if (initialVersionRef.current === null) {
        initialVersionRef.current = version;
      } else if (version !== initialVersionRef.current) {
        setDirty(true);
        setConfirmDiscard(false);
        setRecoverableDraft(null);
      }

      const active = (elements as unknown as SketchElement[]).filter(
        (el) => el && el.isDeleted !== true,
      );
      setCanSubmit(hasDrawableContent({ elements: active }));
      setHasBgImage(hasBackgroundImageElement({ elements: active }));

      const shapeCount = active.filter(
        (el) =>
          (el.type === "rectangle" || el.type === "ellipse" || el.type === "diamond") &&
          el.customData?.mocRole !== "group",
      ).length;
      setCanAutoLayout(shapeCount >= 2);

      if (isNewBlankFlow && version !== initialVersionRef.current) {
        if (draftTimerRef.current !== null) window.clearTimeout(draftTimerRef.current);
        draftTimerRef.current = window.setTimeout(() => {
          saveSketchDraft(draftScope, snapshotDocument());
        }, 800);
      }
    },
    [isNewBlankFlow, draftScope, snapshotDocument],
  );

  const handleCloseClean = useCallback(() => {
    setConfirmDiscard(false);
    onClose();
  }, [onClose]);

  const handleRequestClose = useCallback(() => {
    if (!dirty || confirmDiscard) {
      if (isNewBlankFlow && confirmDiscard) clearSketchDraft(draftScope);
      handleCloseClean();
      return;
    }
    setConfirmDiscard(true);
  }, [dirty, confirmDiscard, isNewBlankFlow, draftScope, handleCloseClean]);

  const handleRestoreDraft = useCallback(async () => {
    if (!recoverableDraft || !apiRef.current) return;
    const { document: hydrated } = await hydrateDocumentFiles(
      recoverableDraft.document,
      request.sessionId,
    );
    if (hydrated.files) {
      for (const [id, entry] of Object.entries(hydrated.files)) {
        if (entry?.ref) fileRefsMapRef.current.set(id, entry.ref);
      }
    }
    const restored = restoreElements(hydrated.elements as never, null);
    const files = toBinaryFiles(hydrated.files);
    if (Object.keys(files).length > 0) {
      apiRef.current.addFiles(Object.values(files));
    }
    apiRef.current.updateScene({ elements: restored });
    apiRef.current.scrollToContent(restored, { fitToContent: true, animate: false });
    setRecoverableDraft(null);
    setDirty(true);
  }, [recoverableDraft, request.sessionId]);

  const handleDismissDraft = useCallback(() => {
    clearSketchDraft(draftScope);
    setRecoverableDraft(null);
  }, [draftScope]);

  const handleChangeAspect = useCallback((nextAspect: AspectPreset) => {
    setAspect(nextAspect);
    const api = apiRef.current;
    if (!api) return;
    const current = api.getSceneElements() as unknown as SketchElement[];
    const nextFrame = createCanvasFrameElement(nextAspect);
    const exists = current.some((el) => el.id === CANVAS_FRAME_ID && el.isDeleted !== true);
    const nextElements = exists
      ? current.map((el) =>
          el.id === CANVAS_FRAME_ID
            ? {
                ...el,
                width: nextFrame.width,
                height: nextFrame.height,
                name: nextFrame.name,
                customData: nextFrame.customData,
              }
            : el,
        )
      : [nextFrame, ...current];
    const restored = restoreElements(nextElements as never, null);
    api.updateScene({ elements: restored });
    api.scrollToContent(restored, { fitToContent: true, animate: false });
  }, []);

  const handleAutoLayout = useCallback(async () => {
    if (!canAutoLayout || autoLayoutRunning || !apiRef.current) return;
    setAutoLayoutRunning(true);
    try {
      const current = snapshotDocument();
      const laid = await autoLayoutDocument(current, "LR");
      const restored = restoreElements(laid.elements as never, null);
      apiRef.current.updateScene({ elements: restored });
      apiRef.current.scrollToContent(restored, { fitToContent: true, animate: false });
    } catch (error) {
      toast.error(String(error));
    } finally {
      setAutoLayoutRunning(false);
    }
  }, [canAutoLayout, autoLayoutRunning, snapshotDocument]);

  const handleDownloadExcalidraw = useCallback(async () => {
    try {
      const doc = snapshotDocument();
      const json = await exportDocumentToFullExcalidrawJson(doc, {
        sessionId: request.sessionId,
      });
      downloadBlob(
        new Blob([json], { type: "application/json" }),
        `${slugifySketchName(request.title ?? request.defaultName)}.excalidraw`,
      );
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    }
  }, [snapshotDocument, request.sessionId, request.title, request.defaultName, t]);

  const buildConfirmPayload = useCallback(async () => {
    const doc = snapshotDocument();
    const { blob, dataUrl, base64 } = await exportDocumentToPng(doc, {
      sessionId: request.sessionId,
      hostDark: effectiveTheme === "dark",
      includeBackground: true,
      scale: 2,
    });
    const filename = buildSketchFilename(request.defaultName ?? request.title, "png");
    const file = new File([blob], filename, { type: "image/png" });
    return {
      file,
      dataUrl,
      base64,
      mediaType: "image/png" as const,
      document: doc,
      mode: request.allowReplace ? confirmMode : ("append" as const),
    };
  }, [snapshotDocument, request, effectiveTheme, confirmMode]);

  const handleConfirm = useCallback(async () => {
    if (!canSubmit || submitting) return;
    setSubmitting(true);
    try {
      const payload = await buildConfirmPayload();
      await request.onConfirm(payload);
      if (isNewBlankFlow) clearSketchDraft(draftScope);
      handleCloseClean();
    } catch (error) {
      toast.error(t("sk.export_failed", { error: String(error) }));
    } finally {
      setSubmitting(false);
    }
  }, [
    canSubmit,
    submitting,
    buildConfirmPayload,
    request,
    isNewBlankFlow,
    draftScope,
    handleCloseClean,
    t,
  ]);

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
  }, [request, canSubmit, submitting, buildConfirmPayload, t]);

  const renderTopRightUI = useCallback(
    () => (
      <div className="flex items-center gap-1.5">
        {isFixedCanvas && (
          <div className="hidden items-center gap-0.5 rounded-lg bg-accent/80 p-0.5 sm:flex">
            {ASPECT_OPTIONS.map((opt) => (
              <button
                key={opt}
                type="button"
                onClick={() => handleChangeAspect(opt)}
                className={cn(
                  "rounded-md px-2 py-1 text-2xs font-medium tabular-nums transition-colors",
                  aspect === opt
                    ? "bg-background text-foreground"
                    : "text-muted-foreground hover:text-foreground",
                )}
              >
                {opt}
              </button>
            ))}
          </div>
        )}

        {canAutoLayout && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                size="xs"
                variant="secondary"
                disabled={autoLayoutRunning}
                onClick={() => void handleAutoLayout()}
                className="h-8 gap-1 px-2.5 text-xs"
              >
                <LayoutGridIcon className="size-3.5" />
                <span className="hidden sm:inline">{t("sk.auto_layout")}</span>
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t("sk.auto_layout")}</TooltipContent>
          </Tooltip>
        )}

        {request.allowReplace && (
          <div className="flex items-center rounded-lg bg-accent/80 p-0.5">
            {(["replace", "append"] as const).map((mode) => (
              <Tooltip key={mode}>
                <TooltipTrigger asChild>
                  <button
                    type="button"
                    onClick={() => setConfirmMode(mode)}
                    className={cn(
                      "rounded-md px-2 py-1 text-xs font-medium capitalize transition-colors",
                      confirmMode === mode
                        ? "bg-background text-foreground"
                        : "text-muted-foreground hover:text-foreground",
                    )}
                  >
                    {mode}
                  </button>
                </TooltipTrigger>
                <TooltipContent>
                  {mode === "replace" ? t("sk.mode_replace_hint") : t("sk.mode_append_hint")}
                </TooltipContent>
              </Tooltip>
            ))}
          </div>
        )}

        {request.onSaveVersion && (
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                size="xs"
                variant="secondary"
                disabled={!canSubmit || submitting}
                onClick={() => void handleSaveVersion()}
                className="h-8 gap-1 px-2.5 text-xs"
              >
                <SaveIcon className="size-3.5" />
                <span className="hidden md:inline">{t("sk.save_version")}</span>
              </Button>
            </TooltipTrigger>
            <TooltipContent>{t("sk.save_version_hint")}</TooltipContent>
          </Tooltip>
        )}

        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              size="xs"
              variant="default"
              disabled={!canSubmit || submitting}
              onClick={() => void handleConfirm()}
              className="h-8 gap-1 px-3 text-xs"
            >
              <CheckIcon className="size-3.5" />
              <span>{request.sourceUri ? "Save & Attach" : "Confirm"}</span>
            </Button>
          </TooltipTrigger>
          <TooltipContent>
            {request.sourceUri ? t("sk.send_new_version_hint") : t("sk.confirm_hint")}
          </TooltipContent>
        </Tooltip>

        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              size="icon-xs"
              variant="ghost"
              aria-label="Toggle fullscreen"
              onClick={() => setFullscreen((v) => !v)}
              className="size-8"
            >
              {fullscreen ? (
                <Minimize2Icon className="size-4" />
              ) : (
                <Maximize2Icon className="size-4" />
              )}
            </Button>
          </TooltipTrigger>
          <TooltipContent>{fullscreen ? "Exit fullscreen" : "Fullscreen"}</TooltipContent>
        </Tooltip>

        <Tooltip>
          <TooltipTrigger asChild>
            <Button
              size="icon-xs"
              variant="ghost"
              aria-label="Close"
              onClick={handleRequestClose}
              className="size-8"
            >
              <XIcon className="size-4" />
            </Button>
          </TooltipTrigger>
          <TooltipContent>Close</TooltipContent>
        </Tooltip>
      </div>
    ),
    [
      isFixedCanvas,
      aspect,
      handleChangeAspect,
      canAutoLayout,
      autoLayoutRunning,
      handleAutoLayout,
      request.allowReplace,
      request.onSaveVersion,
      request.sourceUri,
      confirmMode,
      canSubmit,
      submitting,
      handleSaveVersion,
      handleConfirm,
      fullscreen,
      handleRequestClose,
      t,
    ],
  );

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) handleRequestClose();
      }}
    >
      <DialogContent
        showCloseButton={false}
        onEscapeKeyDown={(e) => {
          // 交由 Excalidraw 内部优先处理 Esc（退出文字编辑/取消选区/复位工具），避免误关画板
          e.preventDefault();
        }}
        onInteractOutside={(e) => {
          e.preventDefault();
        }}
        className={cn(
          "flex flex-col overflow-hidden border-0 bg-background p-0 shadow-[var(--elevation-dialog)]",
          fullscreen
            ? "h-[100dvh] w-[100dvw] max-w-none rounded-none"
            : "h-[92dvh] w-[96dvw] max-w-[1600px] rounded-2xl",
        )}
      >
        <DialogTitle className="sr-only">{request.title ?? t("sk.title")}</DialogTitle>

        <TooltipProvider delayDuration={250}>
          <div className="relative h-full w-full flex-1 overflow-hidden">
            {initialData ? (
              <Excalidraw
                excalidrawAPI={handleApiReady}
                initialData={initialData}
                onChange={handleChange}
                theme={effectiveTheme}
                langCode={locale === "zh" ? "zh-CN" : "en"}
                UIOptions={EXCALIDRAW_UI_OPTIONS}
                handleKeyboardGlobally={false}
                autoFocus
                name={request.title ?? request.defaultName ?? "moc-sketch"}
                renderTopRightUI={renderTopRightUI}
              >
                <MainMenu>
                  <MainMenu.DefaultItems.LoadScene />
                  <MainMenu.DefaultItems.SaveAsImage />
                  <MainMenu.DefaultItems.Export />
                  <MainMenu.Item
                    icon={<DownloadIcon className="size-4" />}
                    onSelect={() => void handleDownloadExcalidraw()}
                  >
                    {t("sk.download_excalidraw")}
                  </MainMenu.Item>
                  <MainMenu.Separator />
                  {canAutoLayout && (
                    <MainMenu.Item
                      icon={<LayoutGridIcon className="size-4" />}
                      onSelect={() => void handleAutoLayout()}
                    >
                      {t("sk.auto_layout")}
                    </MainMenu.Item>
                  )}
                  <MainMenu.DefaultItems.SearchMenu />
                  <MainMenu.DefaultItems.CommandPalette />
                  <MainMenu.DefaultItems.ClearCanvas />
                  <MainMenu.Separator />
                  <MainMenu.DefaultItems.ToggleTheme
                    onSelect={(nextTheme) => {
                      if (nextTheme === "light" || nextTheme === "dark") {
                        setThemeOverride(nextTheme);
                      }
                    }}
                  />
                  <MainMenu.DefaultItems.ChangeCanvasBackground />
                  <MainMenu.DefaultItems.Help />
                </MainMenu>
              </Excalidraw>
            ) : (
              <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
                {loadError ?? t("sk.loading")}
              </div>
            )}

            {/* 顶部未提交草稿恢复提示条 */}
            <FadePresence show={Boolean(recoverableDraft && initialData && !confirmDiscard)}>
              <div className="pointer-events-auto absolute top-16 left-1/2 z-40 flex -translate-x-1/2 items-center gap-2 rounded-xl bg-popover/95 px-3 py-2 text-xs text-foreground shadow-[var(--elevation-popover)] backdrop-blur-md">
                <span>{t("sk.draft_found")}</span>
                <Button size="xs" variant="default" onClick={() => void handleRestoreDraft()}>
                  Restore
                </Button>
                <Button size="xs" variant="ghost" onClick={handleDismissDraft}>
                  Dismiss
                </Button>
              </div>
            </FadePresence>

            {/* 顶部防误关确认条 */}
            <FadePresence show={confirmDiscard}>
              <div className="pointer-events-auto absolute top-16 left-1/2 z-40 flex -translate-x-1/2 items-center gap-2 rounded-xl bg-popover/95 px-3 py-2 text-xs text-foreground shadow-[var(--elevation-popover)] backdrop-blur-md">
                <span>{t("sk.discard_prompt")}</span>
                <Button size="xs" variant="secondary" onClick={() => setConfirmDiscard(false)}>
                  {t("sk.keep_editing")}
                </Button>
                <Button size="xs" variant="destructive" onClick={handleRequestClose}>
                  {t("sk.discard")}
                </Button>
              </div>
            </FadePresence>
          </div>
        </TooltipProvider>
      </DialogContent>
    </Dialog>
  );
}
