// 对话与计划正文里的 ```mermaid 块：内联静态出图，点击图或放大钮打开全屏预览。
// 作为 streamdown 的自定义渲染器替换内置 mermaid：内置版恒拦截滚轮、高度受限，
// 缩放时 will-change 还会让矢量图发糊。

import { CodeIcon, ImageIcon, Maximize2Icon } from "lucide-react";
import { useCallback, useContext, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import {
  CodeBlock,
  CodeBlockCopyButton,
  type CustomRendererProps,
  StreamdownContext,
} from "streamdown";
import {
  DEFAULT_MAX_ZOOM,
  PreviewAction,
  type ZoomContentProps,
  ZoomPreviewDialog,
} from "@/components/common/zoom-preview";
import { resolveUiFontStack } from "@/lib/fonts";
import { useI18n, useT } from "@/lib/i18n";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { useUploadedFonts } from "@/store/fonts";
import { usePrefs } from "@/store/prefs";
import { DiagramPending, useDiagramPreview } from "./diagram-preview";
import {
  type MermaidDiagram,
  mermaidToPng,
  peekMermaid,
  renderMermaid,
  svgWithId,
  uniqueDiagramId,
} from "./mermaid-render";

// 预览初始视图占视口的比例，与图片预览的 92dvw × 86dvh 一致；小图不放大。
const PREVIEW_VIEWPORT_WIDTH = 0.92;
const PREVIEW_VIEWPORT_HEIGHT = 0.86;
// 画板内边距，与 PreviewBoard 的 p-6 一致。
const PREVIEW_PADDING = 24;
// 预览至少能放大到原始尺寸的 3 倍，大图初始缩得很小时也能看清细节。
const MIN_NATURAL_ZOOM = 3;

/** 预览初始视图相对原始尺寸的比例，只用于推算缩放上限；画板尺寸本身由 CSS 随视口变化。 */
function previewFit(diagram: MermaidDiagram): number {
  return Math.max(
    0.05,
    Math.min(
      1,
      (window.innerWidth * PREVIEW_VIEWPORT_WIDTH - PREVIEW_PADDING * 2) / diagram.width,
      (window.innerHeight * PREVIEW_VIEWPORT_HEIGHT - PREVIEW_PADDING * 2) / diagram.height,
    ),
  );
}

type DiagramState = MermaidDiagram | "error" | null;

function cachedState(code: string, dark: boolean, fontFamily: string): DiagramState {
  const settled = peekMermaid(code, dark, fontFamily);
  if (!settled) return null;
  return settled.ok ? settled.diagram : "error";
}

/** 跟随源码、深浅色与界面字体渲染；重渲染期间保留上一张图，切换时不闪回源码。 */
function useMermaidDiagram(code: string, streaming: boolean): DiagramState {
  const dark = useIsDark();
  const fontFamily = usePrefs((state) => state.fontFamily);
  const codeFontFamily = usePrefs((state) => state.codeFontFamily);
  const uploadedFonts = useUploadedFonts((state) => state.fonts);
  const locale = useI18n((state) => state.locale);
  const uiFont = useMemo(
    () => resolveUiFontStack(fontFamily, codeFontFamily, uploadedFonts, locale),
    [fontFamily, codeFontFamily, uploadedFonts, locale],
  );
  const [state, setState] = useState<DiagramState>(() =>
    streaming ? null : cachedState(code, dark, uiFont),
  );
  const draw = useCallback(
    (source: string, signal: AbortSignal, previous: string) =>
      renderMermaid(source, dark, uiFont, signal).catch(() => {
        // 一次收到多行时，半截尾行不应挡住新到的完整语句。跳过图头和已经画过的行。
        const end = source.trimEnd().lastIndexOf("\n");
        if (signal.aborted || end <= previous.trimEnd().length || end === source.indexOf("\n")) {
          return null;
        }
        return renderMermaid(source.slice(0, end), dark, uiFont, signal);
      }),
    [dark, uiFont],
  );
  useDiagramPreview(streaming ? code : null, draw, setState);
  useEffect(() => {
    if (streaming) return;
    let cancelled = false;
    renderMermaid(code, dark, uiFont).then(
      (diagram) => {
        if (!cancelled && diagram) setState(diagram);
      },
      () => {
        if (!cancelled) setState("error");
      },
    );
    return () => {
      cancelled = true;
    };
  }, [code, dark, uiFont, streaming]);
  return state;
}

export function MermaidBlock({
  code,
  language,
  isIncomplete,
  lineNumbers,
}: CustomRendererProps & { lineNumbers?: boolean }) {
  const t = useT();
  const streamdown = useContext(StreamdownContext);
  const state = useMermaidDiagram(code, isIncomplete);
  const diagram = state === "error" ? null : state;
  // 首帧命中同步缓存时直接落位，避免切换会话或滚回时闪一次淡入动画。
  const [skipFade] = useState(() => !isIncomplete && diagram !== null);
  const [open, setOpen] = useState(false);
  const [instanceId] = useState(uniqueDiagramId);
  const svg = useMemo(() => diagram && svgWithId(diagram, instanceId), [diagram, instanceId]);

  // 半句 Mermaid 往往无法解析，只有完整围栏渲染失败才展示源码。
  if (!diagram || !svg) {
    if (isIncomplete || state !== "error") return <DiagramPending />;
    return (
      <CodeBlock
        code={code}
        language={language}
        isIncomplete={isIncomplete}
        lineNumbers={lineNumbers ?? streamdown.lineNumbers}
        className="moc-mermaid-fallback"
      >
        <CodeBlockCopyButton />
      </CodeBlock>
    );
  }

  const openPreview = () => setOpen(true);
  return (
    <div
      data-streamdown="mermaid"
      aria-busy={isIncomplete}
      className={cn(!skipFade && "moc-fade-in", "group/mermaid relative mx-auto my-[1em]")}
      // 按自然尺寸跟随界面字号比例缩放，仅受栏宽约束；不按视口高度强压，避免长时序图/纵向流程图字号缩成蚂蚁字。
      style={{
        width: `calc(${diagram.width}px * var(--moc-font-scale, 1))`,
        maxWidth: "100%",
      }}
    >
      {/* 鼠标点图即开预览；键盘走下方放大钮，图本身不进 Tab 序列。 */}
      <div
        className={cn(
          "[&>svg]:block [&>svg]:h-auto [&>svg]:w-full",
          !isIncomplete && "cursor-zoom-in",
        )}
        onClick={isIncomplete ? undefined : openPreview}
        dangerouslySetInnerHTML={{ __html: svg }}
      />
      {!isIncomplete && (
        <>
          <button
            type="button"
            aria-label={t("mermaid.expand")}
            title={t("mermaid.expand")}
            onClick={openPreview}
            className="absolute top-2 right-2 grid size-7 place-items-center rounded-md border border-border-strong bg-code text-muted-foreground opacity-0 shadow-[var(--code-btn-shadow)] transition-opacity duration-120 hover:text-foreground focus-visible:opacity-100 group-hover/mermaid:opacity-100 pointer-coarse:opacity-100"
          >
            <Maximize2Icon aria-hidden className="size-3.5" />
          </button>
          <MermaidPreview open={open} onOpenChange={setOpen} code={code} diagram={diagram} />
        </>
      )}
    </div>
  );
}

function MermaidPreview({
  open,
  onOpenChange,
  code,
  diagram,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  code: string;
  diagram: MermaidDiagram;
}) {
  const t = useT();
  const [copying, setCopying] = useState(false);

  const copySource = () => {
    void navigator.clipboard.writeText(code);
    toast.success(t("common.copied"));
  };

  const copyPng = () => {
    if (typeof ClipboardItem === "undefined" || !navigator.clipboard?.write) {
      toast.error(t("sk.copy_unsupported"));
      return;
    }
    setCopying(true);
    // PNG 以 Promise 交给 ClipboardItem：Safari 只认点击当下同步发起的 write，渲染与栅格化在其后完成。
    navigator.clipboard
      .write([new ClipboardItem({ "image/png": mermaidToPng(code) })])
      .then(
        () => toast.success(t("common.copied")),
        (error: unknown) =>
          toast.error(
            t("mermaid.copy_png_failed", {
              error: error instanceof Error ? error.message : String(error),
            }),
          ),
      )
      .finally(() => setCopying(false));
  };

  return (
    <ZoomPreviewDialog
      open={open}
      onOpenChange={onOpenChange}
      title={t("mermaid")}
      // 缩放倍数相对初始视图，上限保证至少能看到原始尺寸的 3 倍。
      maxZoom={Math.max(DEFAULT_MAX_ZOOM, MIN_NATURAL_ZOOM / previewFit(diagram))}
      actions={
        <>
          <PreviewAction label={t("mermaid.copy_source")} onClick={copySource}>
            <CodeIcon />
          </PreviewAction>
          <PreviewAction label={t("mermaid.copy_png")} onClick={copyPng} disabled={copying}>
            <ImageIcon />
          </PreviewAction>
        </>
      }
    >
      {(content) => <PreviewBoard content={content} diagram={diagram} />}
    </ZoomPreviewDialog>
  );
}

/** 预览画板：主题底色 + 弹窗投影，和图一起缩放平移；透明底的图放在遮罩上也有足够对比。 */
function PreviewBoard({ content, diagram }: { content: ZoomContentProps; diagram: MermaidDiagram }) {
  // 与内联图同时在页面上，换一份独立 id。
  const [id] = useState(uniqueDiagramId);
  const svg = useMemo(() => svgWithId(diagram, id), [diagram, id]);
  const inset = `${PREVIEW_PADDING * 2}px`;
  return (
    <div
      {...content}
      className={cn(
        "rounded-2xl bg-background p-6 shadow-[var(--elevation-dialog)]",
        content.className,
      )}
    >
      <div
        // 原始尺寸与视口适配取小，等比缩放；窗口尺寸变化时跟着变。
        style={{
          width: `min(${diagram.width}px, ${PREVIEW_VIEWPORT_WIDTH * 100}dvw - ${inset}, (${PREVIEW_VIEWPORT_HEIGHT * 100}dvh - ${inset}) * ${diagram.width / diagram.height})`,
        }}
        className="[&>svg]:block [&>svg]:h-auto [&>svg]:w-full"
        dangerouslySetInnerHTML={{ __html: svg }}
      />
    </div>
  );
}
