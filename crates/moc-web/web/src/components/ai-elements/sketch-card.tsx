// 对话流内联矢量画板卡片（```sketch / ```sketch src="artifact://sketches/*.json"）与侧栏只读预览视图。
// 基于 Excalidraw 懒加载 SVG 渲染（skipInliningFonts: true 零 WASM），遵循 DESIGN.md 无厚重外框、透明底融入主舞台，
// 支持一键「Edit in Sketch」无损协作、Hand-drawn / Clean 两档风格切换、全屏灯箱与 PNG / SVG / .excalidraw 导出。

import {
  AlertTriangleIcon,
  CodeIcon,
  CopyIcon,
  DownloadIcon,
  EyeIcon,
  ImageIcon,
  Maximize2Icon,
  PaletteIcon,
  PanelRightOpenIcon,
  PencilIcon,
  SparklesIcon,
} from "lucide-react";
import { memo, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { CodeBlock } from "@/components/ai-elements/code-block";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { IconButton } from "@/components/common/icon-button";
import {
  DEFAULT_MAX_ZOOM,
  PreviewAction,
  type ZoomContentProps,
  ZoomPreviewDialog,
} from "@/components/common/zoom-preview";
import { compileSketchSource } from "@/components/sketch/compiler";
import {
  exportDocumentToFullExcalidrawJson,
  exportDocumentToPng,
  renderDocumentToSvg,
} from "@/components/sketch/excalidraw-runtime";
import { fromWebSketchStyle, type SketchStylePreset } from "@/components/sketch/theme";
import {
  hasBackgroundImageElement,
  hasExplicitBackgroundColor,
  type SketchDocument,
} from "@/components/sketch/types";
import { Button } from "@/components/ui/button";
import { TooltipProvider } from "@/components/ui/tooltip";
import { resolveArtifactTitle } from "@/lib/artifacts";
import { downloadBlob } from "@/lib/download";
import { useT } from "@/lib/i18n";
import { openSketchForEdit } from "@/lib/sketch-actions";
import { slugifySketchName } from "@/lib/sketch-uri";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { useComposer } from "@/store/composer";
import { openFile } from "@/store/files";
import { usePrefs } from "@/store/prefs";
import {
  loadSketchArtifact,
  sketchArtifactKey,
  useSketchArtifacts,
} from "@/store/sketch-artifacts";
import { useTranscript } from "@/store/transcript";
import { requestComposerFocus } from "@/store/ui";

const INLINE_MAX_HEIGHT = "70dvh";
const PREVIEW_VIEWPORT_WIDTH = 0.92;
const PREVIEW_VIEWPORT_HEIGHT = 0.86;
const PREVIEW_PADDING = 24;
const MIN_NATURAL_ZOOM = 3;

function toggleStylePreset(current: SketchStylePreset): SketchStylePreset {
  return current === "hand-drawn" ? "clean" : "hand-drawn";
}

/** 独立编译结果缓存，防止虚拟列表滚动或主题切换时重复跑 ELK 布局与拉图。 */
type CompiledCacheEntry = {
  doc: SketchDocument;
  warning?: string;
};
const COMPILED_CACHE_LIMIT = 48;
const compiledCache = new Map<string, CompiledCacheEntry>();

function readCompiledCache(key: string): CompiledCacheEntry | undefined {
  const hit = compiledCache.get(key);
  if (hit) {
    compiledCache.delete(key);
    compiledCache.set(key, hit);
  }
  return hit;
}

function writeCompiledCache(key: string, entry: CompiledCacheEntry): void {
  if (compiledCache.has(key)) compiledCache.delete(key);
  compiledCache.set(key, entry);
  if (compiledCache.size > COMPILED_CACHE_LIMIT) {
    const oldest = compiledCache.keys().next().value;
    if (oldest !== undefined) compiledCache.delete(oldest);
  }
}

/** SVG 渲染结果 LRU 缓存，避免重挂载或滚回视口时反复重建 Excalidraw SVG。 */
type RenderedSvgEntry = { svg: string; width: number; height: number };
const SVG_CACHE_LIMIT = 48;
const renderedSvgCache = new Map<string, RenderedSvgEntry>();

function readSvgCache(key: string): RenderedSvgEntry | undefined {
  const hit = renderedSvgCache.get(key);
  if (hit) {
    renderedSvgCache.delete(key);
    renderedSvgCache.set(key, hit);
  }
  return hit;
}

function writeSvgCache(key: string, entry: RenderedSvgEntry): void {
  if (renderedSvgCache.has(key)) renderedSvgCache.delete(key);
  renderedSvgCache.set(key, entry);
  if (renderedSvgCache.size > SVG_CACHE_LIMIT) {
    const oldest = renderedSvgCache.keys().next().value;
    if (oldest !== undefined) renderedSvgCache.delete(oldest);
  }
}

type CompileState =
  | { status: "loading" }
  | { status: "ready"; doc: SketchDocument; warning?: string }
  | { status: "error"; error: string };

function useCompiledSketch(
  rawJson: string | undefined,
  options: {
    enabled: boolean;
    sessionId?: string;
    defaultStyle: SketchStylePreset;
    overrideStyle?: SketchStylePreset;
  },
): CompileState {
  const { enabled, sessionId, defaultStyle, overrideStyle } = options;
  const cacheKey = useMemo(() => {
    if (!rawJson) return "";
    return `${sessionId ?? ""}|${overrideStyle ?? ""}|${defaultStyle}|${rawJson.length}|${rawJson.slice(0, 64)}|${rawJson.slice(-64)}`;
  }, [rawJson, sessionId, overrideStyle, defaultStyle]);

  const [state, setState] = useState<CompileState>(() => {
    if (!enabled || !rawJson) return { status: "loading" };
    const hit = readCompiledCache(cacheKey);
    return hit ? { status: "ready", doc: hit.doc, warning: hit.warning } : { status: "loading" };
  });

  useEffect(() => {
    if (!enabled || !rawJson) return;
    const hit = readCompiledCache(cacheKey);
    if (hit) {
      setState({ status: "ready", doc: hit.doc, warning: hit.warning });
      return;
    }
    let cancelled = false;
    setState({ status: "loading" });
    compileSketchSource(rawJson, {
      sessionId,
      defaultStyle,
      overrideStyle,
    }).then(
      (res) => {
        if (cancelled) return;
        writeCompiledCache(cacheKey, { doc: res.document, warning: res.warning });
        setState({ status: "ready", doc: res.document, warning: res.warning });
      },
      (err: unknown) => {
        if (cancelled) return;
        setState({
          status: "error",
          error: err instanceof Error ? err.message : String(err),
        });
      },
    );
    return () => {
      cancelled = true;
    };
  }, [enabled, rawJson, cacheKey, sessionId, defaultStyle, overrideStyle]);

  return state;
}

function useRenderedSvg(
  doc: SketchDocument | null,
  options: {
    cacheSeed: string;
    sessionId?: string;
    stylePreset: SketchStylePreset;
    hostDark: boolean;
    padding: number;
  },
): { rendered: RenderedSvgEntry | null; renderError: string | null } {
  const { cacheSeed, sessionId, stylePreset, hostDark, padding } = options;
  const key = `${cacheSeed}|${stylePreset}|${hostDark ? "d" : "l"}|${padding}`;
  const [rendered, setRendered] = useState<RenderedSvgEntry | null>(() =>
    doc ? (readSvgCache(key) ?? null) : null,
  );
  const [renderError, setRenderError] = useState<string | null>(null);

  useEffect(() => {
    if (!doc) {
      setRendered(null);
      setRenderError(null);
      return;
    }
    const hit = readSvgCache(key);
    if (hit) {
      setRendered(hit);
      setRenderError(null);
      return;
    }
    let cancelled = false;
    setRenderError(null);
    const hasBg = hasBackgroundImageElement(doc);
    const hasBackdrop = hasBg || hasExplicitBackgroundColor(doc);
    renderDocumentToSvg(doc, {
      sessionId,
      stylePreset,
      hostDark,
      includeBackground: hasBackdrop,
      exportPadding: hasBg ? 0 : padding,
    }).then(
      (res) => {
        if (cancelled) return;
        writeSvgCache(key, res);
        setRendered(res);
      },
      (err: unknown) => {
        if (cancelled) return;
        setRenderError(err instanceof Error ? err.message : String(err));
      },
    );
    return () => {
      cancelled = true;
    };
  }, [doc, key, sessionId, stylePreset, hostDark, padding]);

  return { rendered, renderError };
}

export type SketchCardProps = {
  code: string;
  title?: string;
  src?: string;
  srcError?: string;
  style?: SketchStylePreset;
  complete: boolean;
  sessionId?: string;
};

export const SketchCard = memo(function SketchCard({
  code,
  title,
  src,
  srcError,
  style: fenceStyle,
  complete,
  sessionId,
}: SketchCardProps) {
  const t = useT();
  const dark = useIsDark();
  const globalStylePref = usePrefs((s) => s.sketchStyle);
  const defaultStyle = useMemo(() => fromWebSketchStyle(globalStylePref), [globalStylePref]);
  const [localStyleOverride, setLocalStyleOverride] = useState<SketchStylePreset | undefined>(
    undefined,
  );
  const [showSource, setShowSource] = useState(false);
  const [previewOpen, setPreviewOpen] = useState(false);

  const artifactKey = sessionId && src ? sketchArtifactKey(sessionId, src) : null;
  const artifactEntry = useSketchArtifacts((state) =>
    artifactKey ? state.entries[artifactKey] : undefined,
  );

  useEffect(() => {
    if (!src || !sessionId || !complete) return;
    void loadSketchArtifact(sessionId, src);
  }, [src, sessionId, complete]);

  const rawJson = src ? artifactEntry?.content : code;
  const compiled = useCompiledSketch(rawJson, {
    enabled: complete && !srcError && Boolean(rawJson?.trim()),
    sessionId,
    defaultStyle,
    overrideStyle: fenceStyle,
  });

  const activeDoc = compiled.status === "ready" ? compiled.doc : null;
  const effectiveStyle: SketchStylePreset =
    localStyleOverride ?? fenceStyle ?? activeDoc?.style ?? defaultStyle;
  const cacheSeed = `${sessionId ?? ""}|${src ?? ""}|${rawJson?.length ?? 0}|${rawJson?.slice(0, 48) ?? ""}`;

  const { rendered, renderError } = useRenderedSvg(activeDoc, {
    cacheSeed,
    sessionId,
    stylePreset: effectiveStyle,
    hostDark: dark,
    padding: 20,
  });

  const resolvedTitle = src
    ? resolveArtifactTitle({
        uri: src,
        kind: "sketch",
        widgetFenceTitle: activeDoc?.title || title,
        content: rawJson,
      })
    : activeDoc?.title || title || t("sk.title");
  const readOnly = useTranscript((state) =>
    sessionId ? Boolean(state.bySession[sessionId]?.readOnly) : false,
  );

  const handleEdit = () => {
    if (!activeDoc) return;
    openSketchForEdit(
      sessionId,
      { ...activeDoc, style: effectiveStyle },
      { sourceUri: src, title: resolvedTitle },
    );
  };

  const handleToggleStyle = () => {
    setLocalStyleOverride(toggleStylePreset(effectiveStyle));
  };

  const handleOpenInPanel = () => {
    if (!sessionId || !src) return;
    openFile(sessionId, { kind: "resource", uri: src });
  };

  const handleAskFix = (message: string) => {
    if (!sessionId || readOnly) return;
    const composer = useComposer.getState();
    const prev = composer.drafts[sessionId]?.text ?? "";
    const fixText = src
      ? `Please fix the sketch JSON in ${src}:\n${message}`
      : `Please fix the sketch "${resolvedTitle}" JSON error:\n${message}`;
    composer.setText(sessionId, prev ? `${prev}\n\n${fixText}` : fixText);
    requestComposerFocus();
  };

  const handleCopySvg = async () => {
    if (!activeDoc) return;
    const res = await renderDocumentToSvg(activeDoc, {
      sessionId,
      stylePreset: effectiveStyle,
      hostDark: dark,
      includeBackground: true,
      exportPadding: 20,
    });
    await navigator.clipboard.writeText(res.svg);
    toast.success(t("common.copied"));
  };

  const handleCopyPng = async () => {
    if (!activeDoc) return;
    if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
      toast.error(t("sk.copy_unsupported"));
      return;
    }
    try {
      const pngPromise = exportDocumentToPng(activeDoc, {
        sessionId,
        stylePreset: effectiveStyle,
        hostDark: dark,
        includeBackground: true,
        scale: 2,
      }).then((r) => r.blob);
      await navigator.clipboard.write([new ClipboardItem({ "image/png": pngPromise })]);
      toast.success(t("common.copied"));
    } catch (error) {
      toast.error(
        t("sk.export_failed", { error: error instanceof Error ? error.message : String(error) }),
      );
    }
  };

  const handleDownloadExcalidraw = async () => {
    if (!activeDoc) return;
    try {
      const json = await exportDocumentToFullExcalidrawJson(activeDoc, {
        sessionId,
        stylePreset: effectiveStyle,
      });
      downloadBlob(
        new Blob([json], { type: "application/json" }),
        `${slugifySketchName(resolvedTitle)}.excalidraw`,
      );
    } catch (error) {
      toast.error(
        t("sk.export_failed", { error: error instanceof Error ? error.message : String(error) }),
      );
    }
  };

  if (!complete || (src && !srcError && artifactEntry?.loading && !rawJson)) {
    return (
      <div className="my-2 flex items-center gap-2 rounded-xl bg-code px-3.5 py-2.5 text-xs text-muted-foreground ring-1 ring-inset ring-border-subtle">
        <PencilIcon className="size-3.5 shrink-0 opacity-70" />
        <Shimmer>{!complete ? t("sk.streaming") : t("sk.loading")}</Shimmer>
      </div>
    );
  }

  const fatalError =
    srcError ??
    (src ? artifactEntry?.error : undefined) ??
    (compiled.status === "error" ? compiled.error : undefined) ??
    renderError ??
    undefined;

  if (fatalError) {
    return (
      <div className="my-2 flex flex-col gap-2">
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-code px-3 py-2 text-xs text-muted-foreground ring-1 ring-inset ring-border-subtle">
          <div className="flex min-w-0 items-center gap-2">
            <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
            <span className="truncate">{t("sk.parse_error", { error: fatalError })}</span>
          </div>
          {sessionId && !readOnly && (
            <Button
              size="xs"
              variant="secondary"
              onClick={() => handleAskFix(fatalError)}
              className="gap-1"
            >
              <SparklesIcon className="size-3" />
              {t("sk.fix_with_assistant")}
            </Button>
          )}
        </div>
        {rawJson && <CodeBlock code={rawJson} language="json" />}
      </div>
    );
  }

  if (compiled.status === "loading" || !rendered || !activeDoc) {
    return (
      <div className="my-2 flex items-center gap-2 rounded-xl bg-code px-3.5 py-2.5 text-xs text-muted-foreground ring-1 ring-inset ring-border-subtle">
        <PencilIcon className="size-3.5 shrink-0 opacity-70" />
        <Shimmer>{t("sk.layouting")}</Shimmer>
      </div>
    );
  }

  const styleLabel = effectiveStyle === "hand-drawn" ? t("sk.style_hand") : t("sk.style_clean");
  const hasBg = hasBackgroundImageElement(activeDoc);
  const hasBackdrop = hasBg || hasExplicitBackgroundColor(activeDoc);

  if (showSource) {
    return (
      <div className="my-2 flex flex-col gap-1.5">
        <div className="flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span className="truncate font-medium text-foreground">{resolvedTitle}</span>
          <div className="flex items-center gap-1">
            <Button size="xs" variant="secondary" onClick={() => setShowSource(false)}>
              <EyeIcon className="mr-1 size-3" />
              {t("sk.view_diagram")}
            </Button>
            <Button size="xs" variant="secondary" onClick={handleEdit}>
              <PencilIcon className="mr-1 size-3" />
              {t("sk.edit_in_sketch")}
            </Button>
          </div>
        </div>
        <CodeBlock code={rawJson ?? JSON.stringify(activeDoc, null, 2)} language="json" />
      </div>
    );
  }

  return (
    <TooltipProvider delayDuration={300}>
      <div data-moc-sketch="card" className="group/sketch relative mx-auto my-3 w-full">
        <div className="mb-1.5 flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5 text-xs text-muted-foreground">
            <PencilIcon className="size-3 shrink-0 opacity-70" />
            <span className="truncate font-medium text-foreground/85">{resolvedTitle}</span>
            <span className="shrink-0 whitespace-nowrap text-2xs text-text-tertiary">
              · {styleLabel}
            </span>
          </div>
          <div className="flex items-center gap-0.5 opacity-60 transition-opacity duration-150 focus-within:opacity-100 group-hover/sketch:opacity-100 pointer-coarse:opacity-100">
            <Button
              size="xs"
              variant="secondary"
              onClick={handleEdit}
              className="h-6 gap-1 px-2 text-xs"
            >
              <PencilIcon className="size-3" />
              {t("sk.edit_in_sketch")}
            </Button>
            <IconButton
              label={`${t("sk.style_preset")}: ${styleLabel}`}
              onClick={handleToggleStyle}
              className="size-6"
            >
              <PaletteIcon className="size-3.5" />
            </IconButton>
            {src && sessionId && (
              <IconButton
                label={t("sk.open_in_panel")}
                onClick={handleOpenInPanel}
                className="size-6"
              >
                <PanelRightOpenIcon className="size-3.5" />
              </IconButton>
            )}
            <IconButton
              label={t("sk.view_source")}
              onClick={() => setShowSource(true)}
              className="size-6"
            >
              <CodeIcon className="size-3.5" />
            </IconButton>
            <IconButton
              label={t("mermaid.expand")}
              onClick={() => setPreviewOpen(true)}
              className="size-6"
            >
              <Maximize2Icon className="size-3.5" />
            </IconButton>
          </div>
        </div>

        <div
          className={cn(
            "mx-auto overflow-hidden",
            hasBackdrop && "rounded-xl ring-1 ring-inset ring-border-subtle",
          )}
          style={
            hasBg
              ? {
                  width: rendered.width,
                  maxWidth: `min(100%, ${INLINE_MAX_HEIGHT} * ${rendered.width / Math.max(1, rendered.height)})`,
                }
              : {
                  width: `calc(${rendered.width}px * var(--moc-font-scale, 1))`,
                  maxWidth: "100%",
                }
          }
        >
          {/* biome-ignore lint/a11y/noStaticElementInteractions: 点击矢量画板打开全屏缩放预览 */}
          {/* biome-ignore lint/a11y/useKeyWithClickEvents: 顶部工具栏提供键盘可达的全屏按钮 */}
          <div
            className="cursor-zoom-in [&>svg]:block [&>svg]:h-auto [&>svg]:w-full"
            onClick={() => setPreviewOpen(true)}
            // biome-ignore lint/security/noDangerouslySetInnerHtml: 由 Excalidraw 本地 exportToSvg 生成的矢量图
            dangerouslySetInnerHTML={{ __html: rendered.svg }}
          />
        </div>

        {compiled.status === "ready" && compiled.warning && (
          <p className="mt-1.5 text-2xs text-text-tertiary">{compiled.warning}</p>
        )}

        <SketchZoomPreview
          open={previewOpen}
          onOpenChange={setPreviewOpen}
          title={resolvedTitle}
          svg={rendered.svg}
          width={rendered.width}
          height={rendered.height}
          onEdit={handleEdit}
          onCopyPng={() => void handleCopyPng()}
          onCopySvg={() => void handleCopySvg()}
          onDownloadExcalidraw={() => void handleDownloadExcalidraw()}
          onViewSource={() => {
            setPreviewOpen(false);
            setShowSource(true);
          }}
        />
      </div>
    </TooltipProvider>
  );
});

/** 侧栏文件工作台预览视图：用于 `artifact://sketches/*.json` 的实时矢量渲染与一键编辑入口。 */
export function SketchPreviewView({
  sessionId,
  uri,
  content,
  title: preferredTitle,
  onViewSource,
}: {
  sessionId: string;
  uri: string;
  content: string;
  title?: string;
  onViewSource?: () => void;
}) {
  const t = useT();
  const dark = useIsDark();
  const globalStylePref = usePrefs((s) => s.sketchStyle);
  const defaultStyle = useMemo(() => fromWebSketchStyle(globalStylePref), [globalStylePref]);
  const [localStyle, setLocalStyle] = useState<SketchStylePreset | undefined>(undefined);
  const [previewOpen, setPreviewOpen] = useState(false);

  const compiled = useCompiledSketch(content, {
    enabled: Boolean(content.trim()),
    sessionId,
    defaultStyle,
  });

  const activeDoc = compiled.status === "ready" ? compiled.doc : null;
  const effectiveStyle = localStyle ?? activeDoc?.style ?? defaultStyle;
  const cacheSeed = `panel|${sessionId}|${uri}|${content.length}|${content.slice(0, 48)}`;

  const { rendered, renderError } = useRenderedSvg(activeDoc, {
    cacheSeed,
    sessionId,
    stylePreset: effectiveStyle,
    hostDark: dark,
    padding: 24,
  });

  const title =
    preferredTitle ||
    resolveArtifactTitle({
      uri,
      kind: "sketch",
      backendTitle: activeDoc?.title,
      content,
    });

  const handleEdit = () => {
    if (!activeDoc) return;
    openSketchForEdit(
      sessionId,
      { ...activeDoc, style: effectiveStyle },
      { sourceUri: uri, title },
    );
  };

  const handleCopySvg = async () => {
    if (!activeDoc) return;
    const res = await renderDocumentToSvg(activeDoc, {
      sessionId,
      stylePreset: effectiveStyle,
      hostDark: dark,
      includeBackground: true,
      exportPadding: 20,
    });
    await navigator.clipboard.writeText(res.svg);
    toast.success(t("common.copied"));
  };

  const handleCopyPng = async () => {
    if (!activeDoc) return;
    if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
      toast.error(t("sk.copy_unsupported"));
      return;
    }
    const pngPromise = exportDocumentToPng(activeDoc, {
      sessionId,
      stylePreset: effectiveStyle,
      hostDark: dark,
      includeBackground: true,
      scale: 2,
    }).then((r) => r.blob);
    await navigator.clipboard.write([new ClipboardItem({ "image/png": pngPromise })]);
    toast.success(t("common.copied"));
  };

  const handleDownloadExcalidraw = async () => {
    if (!activeDoc) return;
    const json = await exportDocumentToFullExcalidrawJson(activeDoc, {
      sessionId,
      stylePreset: effectiveStyle,
    });
    downloadBlob(
      new Blob([json], { type: "application/json" }),
      `${slugifySketchName(title)}.excalidraw`,
    );
  };

  return (
    <div className="flex h-full flex-col overflow-hidden">
      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-4">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <span title={title} className="truncate text-sm font-medium text-foreground">
            {title}
          </span>
          {rendered && (
            <span className="shrink-0 whitespace-nowrap text-2xs tabular-nums text-text-tertiary">
              {rendered.width} × {rendered.height}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {activeDoc && rendered && (
            <>
              <Button
                size="xs"
                variant="default"
                onClick={handleEdit}
                className="gap-1 whitespace-nowrap"
              >
                <PencilIcon className="size-3" />
                {t("sk.edit_in_sketch")}
              </Button>
              <Button
                size="xs"
                variant="secondary"
                onClick={() => setLocalStyle(toggleStylePreset(effectiveStyle))}
                className="whitespace-nowrap"
              >
                <PaletteIcon className="mr-1 size-3" />
                {effectiveStyle === "hand-drawn" ? t("sk.style_hand") : t("sk.style_clean")}
              </Button>
              <Button
                size="xs"
                variant="secondary"
                onClick={() => void handleDownloadExcalidraw()}
                className="whitespace-nowrap"
              >
                <DownloadIcon className="mr-1 size-3" />
                .excalidraw
              </Button>
            </>
          )}
          {onViewSource && (
            <IconButton label={t("fe.view_source")} size="xs" onClick={onViewSource}>
              <CodeIcon />
            </IconButton>
          )}
        </div>
      </div>
      {compiled.status === "loading" || (!rendered && !renderError && compiled.status === "ready") ? (
        <div className="flex flex-1 items-center justify-center p-6 text-xs text-muted-foreground">
          <Shimmer>{t("sk.layouting")}</Shimmer>
        </div>
      ) : compiled.status === "error" || renderError || !activeDoc || !rendered ? (
        <div className="p-4 text-xs text-destructive">
          {t("sk.parse_error", {
            error:
              compiled.status === "error"
                ? compiled.error
                : (renderError ?? "Unknown error"),
          })}
        </div>
      ) : (
        <>
          <div className="flex flex-1 items-center justify-center overflow-auto p-6">
            {/* biome-ignore lint/a11y/noStaticElementInteractions: 点击侧栏画板打开全屏缩放预览 */}
            {/* biome-ignore lint/a11y/useKeyWithClickEvents: 顶栏操作提供键盘可达入口 */}
            <div
              className="max-w-full cursor-zoom-in [&>svg]:block [&>svg]:h-auto [&>svg]:max-w-full"
              style={{ width: rendered.width }}
              onClick={() => setPreviewOpen(true)}
              // biome-ignore lint/security/noDangerouslySetInnerHtml: 由 Excalidraw 本地 exportToSvg 生成的矢量图
              dangerouslySetInnerHTML={{ __html: rendered.svg }}
            />
          </div>
          <SketchZoomPreview
            open={previewOpen}
            onOpenChange={setPreviewOpen}
            title={title}
            svg={rendered.svg}
            width={rendered.width}
            height={rendered.height}
            onEdit={handleEdit}
            onCopyPng={() => void handleCopyPng()}
            onCopySvg={() => void handleCopySvg()}
            onDownloadExcalidraw={() => void handleDownloadExcalidraw()}
            onViewSource={onViewSource}
          />
        </>
      )}
    </div>
  );
}

function SketchZoomPreview({
  open,
  onOpenChange,
  title,
  svg,
  width,
  height,
  onEdit,
  onCopyPng,
  onCopySvg,
  onDownloadExcalidraw,
  onViewSource,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  svg: string;
  width: number;
  height: number;
  onEdit: () => void;
  onCopyPng: () => void;
  onCopySvg: () => void;
  onDownloadExcalidraw: () => void;
  onViewSource?: () => void;
}) {
  const t = useT();
  const fit = Math.max(
    0.05,
    Math.min(
      1,
      (typeof window !== "undefined"
        ? window.innerWidth * PREVIEW_VIEWPORT_WIDTH
        : 1000 - PREVIEW_PADDING * 2) / Math.max(1, width),
      (typeof window !== "undefined"
        ? window.innerHeight * PREVIEW_VIEWPORT_HEIGHT
        : 700 - PREVIEW_PADDING * 2) / Math.max(1, height),
    ),
  );
  const inset = `${PREVIEW_PADDING * 2}px`;

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={onOpenChange}
      title={title}
      maxZoom={Math.max(DEFAULT_MAX_ZOOM, MIN_NATURAL_ZOOM / fit)}
      actions={
        <>
          <PreviewAction
            label={t("sk.edit_in_sketch")}
            onClick={() => {
              onOpenChange(false);
              onEdit();
            }}
          >
            <PencilIcon />
          </PreviewAction>
          <PreviewAction label={t("sk.copy_png")} onClick={onCopyPng}>
            <ImageIcon />
          </PreviewAction>
          <PreviewAction label={t("sk.copy_svg")} onClick={onCopySvg}>
            <CopyIcon />
          </PreviewAction>
          <PreviewAction label={t("sk.download_excalidraw")} onClick={onDownloadExcalidraw}>
            <DownloadIcon />
          </PreviewAction>
          {onViewSource && (
            <PreviewAction label={t("sk.view_source")} onClick={onViewSource}>
              <CodeIcon />
            </PreviewAction>
          )}
        </>
      }
    >
      {(content: ZoomContentProps) => (
        <div
          {...content}
          className={cn(
            "rounded-2xl bg-background p-6 shadow-[var(--elevation-dialog)]",
            content.className,
          )}
        >
          <div
            style={{
              width: `min(${width}px, ${PREVIEW_VIEWPORT_WIDTH * 100}dvw - ${inset}, (${PREVIEW_VIEWPORT_HEIGHT * 100}dvh - ${inset}) * ${width / Math.max(1, height)})`,
            }}
            className="[&>svg]:block [&>svg]:h-auto [&>svg]:w-full"
            // biome-ignore lint/security/noDangerouslySetInnerHtml: 由 Excalidraw 本地 exportToSvg 生成的矢量图
            dangerouslySetInnerHTML={{ __html: svg }}
          />
        </div>
      )}
    </ZoomPreviewDialog>
  );
}
