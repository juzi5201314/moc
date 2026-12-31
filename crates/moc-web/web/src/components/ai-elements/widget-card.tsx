// 嵌入式交互 Web 组件卡片：默认柔和灰阶画布（Flush Stage）+ 外置精简眉标与静默操作栏，
// 支持内联 ```widget 围栏与可写会话产物 `artifact://widgets/*.html` 双模渲染、
// 零 FOUC 首帧显影、深浅主题热同步、`window.moc` 安全桥接与右侧面板/全屏展开。

import {
  AlertTriangleIcon,
  CheckIcon,
  CodeIcon,
  CopyIcon,
  DownloadIcon,
  EyeIcon,
  Loader2Icon,
  Maximize2Icon,
  MousePointerClickIcon,
  PanelRightOpenIcon,
  RotateCcwIcon,
  XIcon,
} from "lucide-react";
import { memo, useEffect, useId, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { CodeBlock } from "@/components/ai-elements/code-block";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { IconButton } from "@/components/common/icon-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { TooltipProvider } from "@/components/ui/tooltip";
import { extractTitleFromContent, resolveArtifactTitle } from "@/lib/artifacts";
import {
  collectReferencedUploadedFonts,
  resolveCodeFontStack,
  resolveUiFontStack,
} from "@/lib/fonts";
import { useI18n, useT } from "@/lib/i18n";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { WidgetRepair, appendWidgetPrompt,type WidgetPosition } from "./widget-repair";
import { openFile } from "@/store/files";
import { useUploadedFonts } from "@/store/fonts";
import { usePrefs } from "@/store/prefs";
import { useTranscript } from "@/store/transcript";
import {
  loadWidgetArtifact,
  useWidgetArtifacts,
  widgetArtifactKey,
} from "@/store/widget-artifacts";
import {
  buildStandaloneHtml,
  buildWidgetDocument,
  readWidgetTokens,
} from "./widget-document";
import { sanitizeFilename, type WidgetChrome } from "./widget-fence";
import { useWidgetFontCss } from "./widget-fonts";
import { useWidgetDiagnostics, type Findings } from "./widget-diagnostics";

/** 轻度折中隔离策略：放行脚本、表单、下载与弹窗；不授予 allow-same-origin，阻断读取 moc-token 与宿主 DOM。 */
const WIDGET_SANDBOX =
  "allow-scripts allow-forms allow-downloads allow-popups allow-modals allow-pointer-lock";

const MIN_HEIGHT = 32;
const INITIAL_MEASURE_HEIGHT = 160;
const NARROW_MAX_HEIGHT = 480;
const WIDE_MAX_HEIGHT = 800;
const WIDE_VIEWPORT_QUERY = "(min-width: 640px)";
const HEIGHT_CACHE_LIMIT = 64;
const PAINT_FALLBACK_MS = 450;
const MAX_BRIDGE_COPY_BYTES = 512 * 1024;
const MAX_BRIDGE_PROMPT_BYTES = 16 * 1024;

/** 光标位于 iframe 内时组件变高前在 iframe 元素上派发的冒泡事件；会话列表据此暂停贴底与末尾锚定，让内容向下展开。 */
export const WIDGET_INTERACTIVE_GROW_EVENT = "moc-widget-interactive-grow";

function readResponsiveMaxHeight(): number {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return WIDE_MAX_HEIGHT;
  }
  return window.matchMedia(WIDE_VIEWPORT_QUERY).matches ? WIDE_MAX_HEIGHT : NARROW_MAX_HEIGHT;
}

/** 随视口宽度自适应内联组件最大高度：窄屏 480px，桌面宽屏 800px。 */
function useResponsiveMaxHeight(): number {
  const [maxHeight, setMaxHeight] = useState(readResponsiveMaxHeight);
  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const media = window.matchMedia(WIDE_VIEWPORT_QUERY);
    const update = () => setMaxHeight(media.matches ? WIDE_MAX_HEIGHT : NARROW_MAX_HEIGHT);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, []);
  return maxHeight;
}

/** 有界高度缓存：虚拟列表卸载重挂时复用上次测得高度，避免跳动。 */
const heightCache = new Map<string, number>();

function cacheKey(code: string, title?: string, chrome: WidgetChrome = "flush"): string {
  // 取长度与首尾片段拼键，避免长源码整串常驻内存作键。
  const head = code.slice(0, 64);
  const tail = code.slice(-64);
  return `${chrome}:${title ?? ""}:${code.length}:${head}:${tail}`;
}

function readCachedHeight(key: string): number | undefined {
  return heightCache.get(key);
}

function writeCachedHeight(key: string, height: number): void {
  if (heightCache.has(key)) heightCache.delete(key);
  heightCache.set(key, height);
  if (heightCache.size > HEIGHT_CACHE_LIMIT) {
    const oldest = heightCache.keys().next().value;
    if (oldest !== undefined) heightCache.delete(oldest);
  }
}

function clampHeight(value: number, maxHeight: number): number {
  return Math.max(MIN_HEIGHT, Math.min(maxHeight, Math.ceil(value)));
}

export type WidgetFrameProps = {
  code: string;
  title: string;
  reloadNonce: number;
  chrome?: WidgetChrome;
  tailwind?: boolean;
  maxHeight?: number;
  initialHeight: number;
  fillHeight?: boolean;
  suspended?: boolean;
  onMeasuredHeight?: (height: number) => void;
  onFillPrompt?: (text: string) => boolean;
  onError: (message: string) => void;
  onDiagnostics?: (issues:Findings)=>void;
};

/** 独立可复用的沙盒 iframe 运行时：行内 WidgetCard 与右侧 EditorArea 共用同一套隔离、主题热同步与桥接协议。 */
export function WidgetFrame({
  code,
  title,
  reloadNonce,
  chrome = "flush",
  tailwind = true,
  maxHeight = WIDE_MAX_HEIGHT,
  initialHeight,
  fillHeight = false,
  suspended = false,
  onMeasuredHeight,
  onFillPrompt,
  onError,
  onDiagnostics,
}: WidgetFrameProps) {
  const t = useT();
  const dark = useIsDark();
  const fontFamily = usePrefs((state) => state.fontFamily);
  const codeFontFamily = usePrefs((state) => state.codeFontFamily);
  const fontSize = usePrefs((state) => state.fontSize);
  const uploadedFonts = useUploadedFonts((state) => state.fonts);
  const codeSize = usePrefs((state) => state.codeFontSize);
  const locale = useI18n((state) => state.locale);
  const lang = locale === "zh" ? "zh-CN" : "en";
  const faces = useMemo(() => collectReferencedUploadedFonts([
    resolveUiFontStack(fontFamily, codeFontFamily, uploadedFonts, lang),
    resolveCodeFontStack(codeFontFamily, uploadedFonts),
  ], uploadedFonts), [fontFamily, codeFontFamily, uploadedFonts, lang]);
  const fontCss = useWidgetFontCss(faces);
  const rawId = useId();
  const codeRef = useRef(code);
  const codeRevRef = useRef(0);
  if (codeRef.current !== code) {
    codeRef.current = code;
    codeRevRef.current += 1;
  }
  const instanceId = useMemo(
    () => `w-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}-${reloadNonce}-${chrome}-${Number(tailwind)}-${codeRevRef.current}`,
    [rawId, reloadNonce, chrome, tailwind, code],
  );
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const renderedRef = useRef(false);
  const sentThemeSigRef = useRef("");
  // 光标是否停在 iframe 内，以及期间被推迟的最新缩矮高度。
  const pointerInsideRef = useRef(false);
  const pendingShrinkRef = useRef<number | null>(null);
  const [frameHeight, setFrameHeight] = useState(initialHeight);
  const [painted, setPainted] = useState(false);
  const renderedHeight = clampHeight(frameHeight, maxHeight);
  const [inspectedId, setInspectedId] = useState<string | null>(null);

  useEffect(() => {
    setFrameHeight(initialHeight);
  }, [initialHeight]);

  // 保持最新回调与配置供 ready/bridge 握手读取，避免主题切换触发 iframe 重载。
  const themeSig = `${dark ? 1 : 0}:${fontFamily}:${codeFontFamily}:${fontSize}:${codeSize}:${lang}:${fontCss.length}:${uploadedFonts.map((f) => f.id).join(",")}`;
  const diagnostics = useWidgetDiagnostics(iframeRef, instanceId, themeSig, inspectedId === instanceId && !suspended, onDiagnostics);
  const latestRef = useRef({
    code,
    dark,
    fontFamily,
    codeFontFamily,
    fontSize,
    codeSize,
    uploadedFonts,
    fontCss,
    lang,
    themeSig,
    chrome,
    tailwind,
    maxHeight,
    renderedHeight,
    fillHeight,
    suspended,
    onMeasuredHeight,
    onFillPrompt,
    onError,
    copiedText: t("widget.copied"),
  });
  latestRef.current = {
    code,
    dark,
    fontFamily,
    codeFontFamily,
    fontSize,
    codeSize,
    uploadedFonts,
    fontCss,
    lang,
    themeSig,
    chrome,
    tailwind,
    maxHeight,
    renderedHeight,
    fillHeight,
    suspended,
    onMeasuredHeight,
    onFillPrompt,
    onError,
    copiedText: t("widget.copied"),
  };

  // 重置或源码变更时重新建立握手，并设超时保底防止坏脚本永久隐藏。
  // biome-ignore lint/correctness/useExhaustiveDependencies: instanceId/code 变化即新建或重载 iframe
  useEffect(() => {
    renderedRef.current = false;
    sentThemeSigRef.current = "";
    setPainted(false);
    setInspectedId(null);
    const timer = window.setTimeout(() => setPainted(true), PAINT_FALLBACK_MS);
    return () => window.clearTimeout(timer);
  }, [instanceId, code]);

  // 同一 instanceId 生命周期内统一管理桥接消息与三路光标状态信号：
  // 1) 桥接脚本上报的 pointer 消息保证 enter 排在悬停 resize 之前，并覆盖直接移出窗口；
  // 2) iframe 元素 pointerenter/pointerleave 在组件脚本拦截事件时仍有效；
  // 3) 光标在内时在父文档挂被动 pointermove，兜住拖拽或元素替换导致的离开事件丢失。
  useEffect(() => {
    const iframe = iframeRef.current;
    let docMoveBound = false;

    const onDocPointerMove = (event: PointerEvent) => {
      if (event.target === iframeRef.current) return;
      leavePointer();
    };

    const enterPointer = () => {
      if (pointerInsideRef.current || latestRef.current.fillHeight || latestRef.current.suspended) {
        return;
      }
      pointerInsideRef.current = true;
      if (!docMoveBound) {
        document.addEventListener("pointermove", onDocPointerMove, { passive: true });
        docMoveBound = true;
      }
    };

    const leavePointer = () => {
      if (docMoveBound) {
        document.removeEventListener("pointermove", onDocPointerMove);
        docMoveBound = false;
      }
      pointerInsideRef.current = false;
      const pending = pendingShrinkRef.current;
      if (pending === null) return;
      pendingShrinkRef.current = null;
      const next = clampHeight(pending, latestRef.current.maxHeight);
      setFrameHeight(next);
      latestRef.current.onMeasuredHeight?.(next);
    };

    const buildThemePayload = () => {
      const current = latestRef.current;
      const baseTokens = readWidgetTokens(current.dark);
      const tokens = {
        ...baseTokens,
        fontSans: resolveUiFontStack(
          current.fontFamily,
          current.codeFontFamily,
          current.uploadedFonts,
          current.lang,
        ),
        fontMono: resolveCodeFontStack(current.codeFontFamily, current.uploadedFonts),
        fontSize: `${current.fontSize}px`,
        codeSize: `${current.codeSize}px`,
      };
      return { current, tokens };
    };

    const replyAck = (targetWindow: Window, reqId: unknown, ok: boolean) => {
      if (typeof reqId !== "number") return;
      targetWindow.postMessage({ channel: "moc-widget", id: instanceId, type: "ack", reqId, ok }, "*");
    };

    const handleMessage = (event: MessageEvent) => {
      const targetWindow = iframeRef.current?.contentWindow;
      if (!targetWindow || event.source !== targetWindow) return;
      const data = event.data;
      if (
        !data ||
        typeof data !== "object" ||
        data.channel !== "moc-widget" ||
        data.id !== instanceId
      ) {
        return;
      }

      if (data.type === "ready" && !renderedRef.current) {
        renderedRef.current = true;
        const { current, tokens } = buildThemePayload();
        sentThemeSigRef.current = current.themeSig;
        const html = buildWidgetDocument(current.code, {
          id: instanceId,
          dark: current.dark,
          tokens,
          fontCss: current.fontCss,
          lang: current.lang,
          chrome: current.chrome,
          tailwind: current.tailwind,
          fillHeight: current.fillHeight,
        });
        // opaque origin iframe 必须使用 "*"，安全靠 source === contentWindow 与随机 instanceId 保证。
        targetWindow.postMessage({ channel: "moc-widget", id: instanceId, type: "render", html }, "*");
        return;
      }

      if (data.type === "painted") {
        // render 发出到桥接脚本就绪之间若切换了主题或字号，此处补推一次避免漏同步。
        if (sentThemeSigRef.current !== latestRef.current.themeSig) {
          const { current, tokens } = buildThemePayload();
          sentThemeSigRef.current = current.themeSig;
          targetWindow.postMessage(
            {
              channel: "moc-widget",
              id: instanceId,
              type: "theme",
              dark: current.dark,
              tokens,
              fontCss: current.fontCss,
            },
            "*",
          );
        }
        if (
          !latestRef.current.fillHeight &&
          !latestRef.current.suspended &&
          typeof data.height === "number" &&
          Number.isFinite(data.height) &&
          data.height > 0
        ) {
          const next = clampHeight(data.height, latestRef.current.maxHeight);
          setFrameHeight(next);
          latestRef.current.onMeasuredHeight?.(next);
        }
        setPainted(true);
        setInspectedId(instanceId);
        return;
      }

      if (data.type === "diagnostics" && renderedRef.current && !latestRef.current.suspended) {
        diagnostics.current(data);
        return;
      }
      if (data.type === "pointer" && typeof data.inside === "boolean") {
        if (data.inside) enterPointer();
        else leavePointer();
        return;
      }

      if (data.type === "resize" && typeof data.height === "number" && Number.isFinite(data.height)) {
        const current = latestRef.current;
        if (current.fillHeight || current.suspended) return;
        const next = clampHeight(data.height, current.maxHeight);
        if (pointerInsideRef.current) {
          if (next < current.renderedHeight) {
            pendingShrinkRef.current = next;
            return;
          }
          pendingShrinkRef.current = null;
          // 先通知会话列表改为向下展开，与下方高度更新合并到同一次渲染。
          if (next > current.renderedHeight) {
            iframeRef.current?.dispatchEvent(
              new CustomEvent(WIDGET_INTERACTIVE_GROW_EVENT, { bubbles: true }),
            );
          }
        }
        setFrameHeight(next);
        current.onMeasuredHeight?.(next);
        return;
      }

      if (data.type === "copy") {
        const text = typeof data.text === "string" ? data.text : "";
        if (!text || text.length > MAX_BRIDGE_COPY_BYTES || !navigator.clipboard?.writeText) {
          replyAck(targetWindow, data.reqId, false);
          return;
        }
        void navigator.clipboard
          .writeText(text)
          .then(() => {
            toast.success(latestRef.current.copiedText);
            replyAck(targetWindow, data.reqId, true);
          })
          .catch(() => {
            replyAck(targetWindow, data.reqId, false);
          });
        return;
      }

      if (data.type === "fill-prompt") {
        const text = typeof data.text === "string" ? data.text.trim() : "";
        if (!text || text.length > MAX_BRIDGE_PROMPT_BYTES || !latestRef.current.onFillPrompt) {
          replyAck(targetWindow, data.reqId, false);
          return;
        }
        const ok = latestRef.current.onFillPrompt(text);
        replyAck(targetWindow, data.reqId, ok);
        return;
      }

      if (data.type === "error" && typeof data.message === "string" && data.message.length <= 1024) {
        const loc =
          typeof data.line === "number" && data.line > 0
            ? typeof data.column === "number" && data.column > 0
              ? ` (L${data.line}:${data.column})`
              : ` (L${data.line})`
            : "";
        latestRef.current.onError(`${data.message}${loc}`);
      }
    };

    iframe?.addEventListener("pointerenter", enterPointer);
    iframe?.addEventListener("pointerleave", leavePointer);
    window.addEventListener("message", handleMessage);
    return () => {
      iframe?.removeEventListener("pointerenter", enterPointer);
      iframe?.removeEventListener("pointerleave", leavePointer);
      window.removeEventListener("message", handleMessage);
      if (docMoveBound) {
        document.removeEventListener("pointermove", onDocPointerMove);
      }
      pointerInsideRef.current = false;
      pendingShrinkRef.current = null;
    };
  }, [instanceId,diagnostics]);

  // 宿主浅/深色、字号或字体切换时向已渲染 iframe 热推送变量与 @font-face，不丢当前交互状态。
  useEffect(() => {
    if (!renderedRef.current) return;
    const targetWindow = iframeRef.current?.contentWindow;
    if (!targetWindow) return;
    const baseTokens = readWidgetTokens(dark);
    const tokens = {
      ...baseTokens,
      fontSans: resolveUiFontStack(fontFamily, codeFontFamily, uploadedFonts, lang),
      fontMono: resolveCodeFontStack(codeFontFamily, uploadedFonts),
      fontSize: `${fontSize}px`,
      codeSize: `${codeSize}px`,
    };
    sentThemeSigRef.current = themeSig;
    targetWindow.postMessage(
      {
        channel: "moc-widget",
        id: instanceId,
        type: "theme",
        dark,
        tokens,
        fontCss,
      },
      "*",
    );
  }, [dark, fontFamily, codeFontFamily, fontSize, codeSize, uploadedFonts, instanceId, lang, themeSig, fontCss]);

  return (
    <iframe
      ref={iframeRef}
      key={instanceId}
      title={title}
      src={`/widget-host#${instanceId}`}
      sandbox={WIDGET_SANDBOX}
      className={cn(
        "block w-full border-0 transition-opacity duration-150",
        chrome === "flush" ? "bg-transparent" : "bg-card",
        fillHeight && "h-full flex-1",
        painted ? "opacity-100" : "opacity-0",
      )}
      style={fillHeight ? undefined : { height: renderedHeight }}
    />
  );
}

type WidgetCardProps = {
  code: string;
  title?: string;
  height?: number;
  src?: string;
  srcError?: string;
  chrome?: WidgetChrome;
  tailwind?: boolean;
  complete: boolean;
  sessionId?: string;
  position?: WidgetPosition;
};

type WidgetMode = "preview" | "code";

function StreamingSource({ code }: { code: string }) {
  const preRef = useRef<HTMLPreElement>(null);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 流式追加源码时自动滚到底部
  useEffect(() => {
    const el = preRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [code]);

  return (
    <pre
      ref={preRef}
      className="m-0 h-[220px] overflow-auto bg-code px-4 py-3 font-mono text-xs leading-relaxed text-muted-foreground"
    >
      <code>{code}</code>
    </pre>
  );
}

export const WidgetCard = memo(function WidgetCard({
  code,
  title,
  height,
  src,
  srcError,
  chrome = "flush",
  tailwind = true,
  complete,
  sessionId,
  position,
}: WidgetCardProps) {
  const t = useT();
  const dark = useIsDark();
  const locale = useI18n((state) => state.locale);
  const readOnly = useTranscript((state) =>
    sessionId ? Boolean(state.bySession[sessionId]?.readOnly) : false,
  );

  // Artifact 模式：从会话空间 `artifact://widgets/<name>.html` 异步加载并跟随 write/edit 热更新。
  const artifactKey = src && sessionId ? widgetArtifactKey(sessionId, src) : null;
  const artifact = useWidgetArtifacts((state) =>
    artifactKey ? state.entries[artifactKey] : undefined,
  );

  useEffect(() => {
    if (!src || !sessionId || !complete) return;
    void loadWidgetArtifact(sessionId, src);
  }, [src, sessionId, complete]);

  const effectiveCode = src ? (artifact?.content ?? "") : code;
  const artifactLoading = Boolean(src && complete && (!artifact || artifact.loading) && !artifact?.content);
  const artifactError = srcError ?? (src ? artifact?.error : undefined);
  const readyToRender = complete && !artifactError && (!src || typeof artifact?.content === "string");

  const resolvedTitle = src
    ? resolveArtifactTitle({
        uri: src,
        kind: "widget",
        widgetFenceTitle: title,
        content: artifact?.content,
      })
    : title?.trim() || extractTitleFromContent("widget.html", code) || t("widget.default_title");
  const key = useMemo(
    () => cacheKey(effectiveCode || src || "", resolvedTitle, chrome),
    [effectiveCode, src, resolvedTitle, chrome],
  );
  const responsiveMaxHeight = useResponsiveMaxHeight();
  const maxInlineHeight = Math.max(height ?? responsiveMaxHeight, responsiveMaxHeight);
  const initialHeight = useMemo(
    () => readCachedHeight(key) ?? height ?? INITIAL_MEASURE_HEIGHT,
    [key, height],
  );
  const [inlineHeight, setInlineHeight] = useState(initialHeight);
  useEffect(() => {
    setInlineHeight(initialHeight);
  }, [initialHeight]);

  const [mode, setMode] = useState<WidgetMode>("preview");
  const userPickedTabRef = useRef(false);
  const prevCompleteRef = useRef(complete);
  const [reloadNonce, setReloadNonce] = useState(0);
  const [copied, setCopied] = useState(false);
  const [errorCopied, setErrorCopied] = useState(false);
  const [fullscreen, setFullscreen] = useState(false);
  const [errors, setErrors] = useState<string[]>([]);
  const [issues,setIssues]=useState<Findings>([]);

  // 围栏闭合时自动从流式代码视图切入预览（尊重用户在流式期间主动点选「代码」）。
  useEffect(() => {
    if (!prevCompleteRef.current && complete && !userPickedTabRef.current) {
      setMode("preview");
    }
    prevCompleteRef.current = complete;
  }, [complete]);

  // 源码变更或手动重置时清空旧报错。
  // biome-ignore lint/correctness/useExhaustiveDependencies: 源码变化或重置时重置错误列表
  useEffect(() => {
    setErrors([]);
  }, [effectiveCode, reloadNonce]);

  const lineCount = useMemo(
    () => (effectiveCode ? effectiveCode.split("\n").length : 0),
    [effectiveCode],
  );
  const effectiveMode: WidgetMode = complete ? mode : "code";
  const isFlush = chrome === "flush";

  const pushError = (message: string) => {
    setErrors((prev) => {
      if (prev.includes(message)) return prev;
      return [...prev.slice(-9), message];
    });
  };

  const handleCopyCode = () => {
    if (!effectiveCode) return;
    void navigator.clipboard.writeText(effectiveCode);
    setCopied(true);
    toast.success(t("widget.copied"));
    window.setTimeout(() => setCopied(false), 1200);
  };

  const handleExportHtml = () => {
    if (!effectiveCode) return;
    const html = buildStandaloneHtml(effectiveCode, {
      title: resolvedTitle,
      dark,
      tokens: readWidgetTokens(dark),
      lang: locale === "zh" ? "zh-CN" : "en",
      chrome,
      tailwind,
    });
    const blob = new Blob([html], { type: "text/html;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = sanitizeFilename(resolvedTitle);
    document.body.append(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
  };

  const handleReset = () => {
    setErrors([]);
    if (src && sessionId) {
      void loadWidgetArtifact(sessionId, src, { silent: true });
    }
    setReloadNonce((n) => n + 1);
  };

  const handleOpenInPanel = () => {
    if (!src || !sessionId) return;
    setFullscreen(false);
    openFile(sessionId, { kind: "resource", uri: src }, { pin: true });
  };

  const handleFillPrompt =
    sessionId && !readOnly
      ? (text: string): boolean => {
          appendWidgetPrompt(sessionId,text);
          setFullscreen(false);
          toast.success(t("widget.prompt_filled"));
          return true;
        }
      : undefined;

  const handleCopyError = () => {
    void navigator.clipboard.writeText(errors.join("\n"));
    setErrorCopied(true);
    window.setTimeout(() => setErrorCopied(false), 1200);
  };

  const repair = readyToRender && effectiveMode === "preview" && <WidgetRepair issues={issues} src={src} position={position} fill={handleFillPrompt} />;

  const renderToolbar = (inDialog: boolean) => (
    <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-subtle bg-panel/60 px-3">
      <div className="flex min-w-0 items-center gap-2">
        {!complete && <Loader2Icon className="size-3.5 shrink-0 animate-spin text-text-tertiary" />}
        <span className="truncate text-ui font-medium text-foreground">{resolvedTitle}</span>
        {!complete && !src && (
          <span className="shrink-0 text-xs tabular-nums text-text-tertiary">
            {t("widget.generating_lines", { n: lineCount })}
          </span>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-1">
        <div className="flex items-center gap-0.5">
          {(["preview", "code"] as const).map((tab) => {
            const selected = effectiveMode === tab;
            const disabled = !readyToRender && tab === "preview";
            return (
              <button
                key={tab}
                type="button"
                disabled={disabled}
                onClick={() => {
                  userPickedTabRef.current = true;
                  setMode(tab);
                }}
                className={cn(
                  "rounded-md px-2 py-0.5 text-xs transition-colors",
                  selected
                    ? "bg-accent text-foreground"
                    : "text-muted-foreground hover:text-foreground",
                  disabled && "cursor-not-allowed opacity-45 hover:text-muted-foreground",
                )}
              >
                {t(tab === "preview" ? "widget.preview" : "widget.code")}
              </button>
            );
          })}
        </div>
        {inDialog===fullscreen && repair}
        {readyToRender && (
          <IconButton label={t("widget.reset")} size="xs" onClick={handleReset}>
            <RotateCcwIcon />
          </IconButton>
        )}
        {effectiveCode && (
          <IconButton label={t("widget.copy")} size="xs" onClick={handleCopyCode}>
            {copied ? <CheckIcon className="text-success" /> : <CopyIcon />}
          </IconButton>
        )}
        {readyToRender && (
          <IconButton label={t("widget.export")} size="xs" onClick={handleExportHtml}>
            <DownloadIcon />
          </IconButton>
        )}
        {src && sessionId && !inDialog && (
          <IconButton label={t("widget.open_panel")} size="xs" onClick={handleOpenInPanel}>
            <PanelRightOpenIcon />
          </IconButton>
        )}
        {inDialog ? (
          <IconButton label={t("widget.close")} size="xs" onClick={() => setFullscreen(false)}>
            <XIcon />
          </IconButton>
        ) : (
          readyToRender && (
            <IconButton label={t("widget.fullscreen")} size="xs" onClick={() => setFullscreen(true)}>
              <Maximize2Icon />
            </IconButton>
          )
        )}
      </div>
    </div>
  );

  /** 柔和画布模式的外置眉标：左缘对齐正文、只留点击图标与 Interactive 徽标，右侧操作栏低透明常驻且不遮挡画布内容。 */
  const renderStageEyebrow = () => (
    <div className="mb-1.5 flex min-h-6 items-center justify-between gap-2">
      <Badge variant="secondary" className="cursor-default font-normal">
        <MousePointerClickIcon aria-hidden="true" />
        <span>{t("widget.interactive")}</span>
      </Badge>
      {!fullscreen && (
        <div className="flex shrink-0 items-center gap-0.5 opacity-45 transition-opacity duration-150 group-hover/widget:opacity-100 group-focus-within/widget:opacity-100 pointer-coarse:opacity-100">
          {repair}
          <IconButton
            label={effectiveMode === "preview" ? t("widget.code") : t("widget.preview")}
            size="xs"
            onClick={() => {
              userPickedTabRef.current = true;
              setMode((prev) => (prev === "preview" ? "code" : "preview"));
            }}
          >
            {effectiveMode === "preview" ? <CodeIcon /> : <EyeIcon />}
          </IconButton>
          <IconButton label={t("widget.reset")} size="xs" onClick={handleReset}>
            <RotateCcwIcon />
          </IconButton>
          <IconButton label={t("widget.copy")} size="xs" onClick={handleCopyCode}>
            {copied ? <CheckIcon className="text-success" /> : <CopyIcon />}
          </IconButton>
          <IconButton label={t("widget.export")} size="xs" onClick={handleExportHtml}>
            <DownloadIcon />
          </IconButton>
          {src && sessionId && (
            <IconButton label={t("widget.open_panel")} size="xs" onClick={handleOpenInPanel}>
              <PanelRightOpenIcon />
            </IconButton>
          )}
          <IconButton label={t("widget.fullscreen")} size="xs" onClick={() => setFullscreen(true)}>
            <Maximize2Icon />
          </IconButton>
        </div>
      )}
    </div>
  );

  const renderErrorBar = (detached: boolean) => {
    if (errors.length === 0 || effectiveMode !== "preview") return null;
    const latest = errors[errors.length - 1];
    return (
      <div
        role="alert"
        className={cn(
          "flex shrink-0 items-center justify-between gap-2 bg-destructive/10 px-3 py-2 text-xs text-destructive",
          detached ? "mt-2 rounded-xl" : "border-t border-border-subtle",
        )}
      >
        <div className="flex min-w-0 flex-1 items-center gap-1.5">
          <AlertTriangleIcon className="size-3.5 shrink-0" />
          <span className="truncate font-mono">{latest}</span>
          {errors.length > 1 && (
            <span className="shrink-0 text-2xs opacity-80">
              {t("widget.error_more", { n: errors.length - 1 })}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={handleCopyError}
            className="h-6 px-2 text-xs text-destructive hover:bg-destructive/10 hover:text-destructive"
          >
            {errorCopied ? t("widget.error_copied") : t("widget.copy_error")}
          </Button>
        </div>
      </div>
    );
  };

  const renderCode = (fillHeight: boolean) => (
    <div className={cn("overflow-auto bg-code", fillHeight ? "min-h-0 flex-1" : "max-h-[560px]")}>
      <CodeBlock
        code={effectiveCode}
        language="html"
        showLineNumbers
        className="rounded-none border-0 bg-transparent [&_code]:text-xs [&_pre]:!bg-transparent [&_pre]:text-xs"
      />
    </div>
  );

  // Artifact 加载异常或非法 src 时给出安静的错误条。
  if (artifactError && !effectiveCode) {
    return (
      <div
        role="alert"
        className="my-2 flex items-center gap-2 rounded-xl bg-destructive/10 px-3 py-2 text-xs text-destructive"
      >
        <AlertTriangleIcon className="size-3.5 shrink-0" />
        <span className="min-w-0 flex-1 truncate">
          {t("widget.load_failed", { error: artifactError })}
        </span>
      </div>
    );
  }

  // Artifact 首次加载中：轻盈单行占位，不渲染 220px 滚动源码框。
  if (artifactLoading || (!complete && Boolean(src))) {
    return (
      <div className="my-2 flex items-center gap-2 py-2 text-xs text-muted-foreground">
        <Loader2Icon className="size-3.5 shrink-0 animate-spin text-text-tertiary" />
        <Shimmer duration={1.8}>{resolvedTitle}</Shimmer>
      </div>
    );
  }

  // Flush 默认预览态（闭合完成且处于预览模式）：外置精简眉标 + 柔和灰阶发丝画布，零投影融入正文列。
  const showFlushInline = isFlush && readyToRender && effectiveMode === "preview";

  return (
    <TooltipProvider>
      {showFlushInline ? (
        <div className="group/widget my-3.5 min-w-0">
          {renderStageEyebrow()}
          <div
            data-widget-stage="flush"
            className="rounded-xl bg-widget-stage p-4 ring-1 ring-inset ring-border-subtle"
          >
            {fullscreen ? (
              <div style={{ height: inlineHeight }} className="bg-transparent" />
            ) : (
              <WidgetFrame
                code={effectiveCode}
                title={resolvedTitle}
                reloadNonce={reloadNonce}
                chrome="flush"
                tailwind={tailwind}
                maxHeight={maxInlineHeight}
                initialHeight={inlineHeight}
                onMeasuredHeight={(measured) => {
                  writeCachedHeight(key, measured);
                  setInlineHeight(measured);
                }}
                onFillPrompt={handleFillPrompt}
                onError={pushError}
                onDiagnostics={setIssues}
              />
            )}
          </div>
          {renderErrorBar(true)}
        </div>
      ) : (
        <div className="my-3 overflow-hidden rounded-xl border border-border bg-card">
          {renderToolbar(false)}
          {!complete ? (
            <StreamingSource code={effectiveCode} />
          ) : fullscreen ? (
            effectiveMode === "preview" ? (
              <div style={{ height: inlineHeight }} className="bg-card" />
            ) : (
              renderCode(false)
            )
          ) : (
            <>
              <div className={cn(effectiveMode !== "preview" && "hidden")}>
                <WidgetFrame
                  code={effectiveCode}
                  title={resolvedTitle}
                  reloadNonce={reloadNonce}
                  chrome={chrome}
                  tailwind={tailwind}
                  maxHeight={maxInlineHeight}
                  initialHeight={inlineHeight}
                  suspended={effectiveMode !== "preview"}
                  onMeasuredHeight={(measured) => {
                    writeCachedHeight(key, measured);
                    setInlineHeight(measured);
                  }}
                  onFillPrompt={handleFillPrompt}
                  onError={pushError}
                onDiagnostics={setIssues}
                />
              </div>
              {effectiveMode === "code" && renderCode(false)}
            </>
          )}
          {renderErrorBar(false)}
        </div>
      )}

      <Dialog open={fullscreen} onOpenChange={setFullscreen}>
        <DialogContent
          showCloseButton={false}
          className="flex h-[88vh] max-w-[min(94vw,1400px)] flex-col gap-0 overflow-hidden p-0 sm:max-w-[min(94vw,1400px)]"
        >
          <DialogTitle className="sr-only">{resolvedTitle}</DialogTitle>
          {renderToolbar(true)}
          <div className="flex min-h-0 flex-1 flex-col bg-background">
            <div
              className={cn(
                "flex min-h-0 flex-1 flex-col",
                isFlush && "p-4",
                effectiveMode !== "preview" && "hidden",
              )}
            >
              <WidgetFrame
                code={effectiveCode}
                title={resolvedTitle}
                reloadNonce={reloadNonce}
                chrome={chrome}
                tailwind={tailwind}
                initialHeight={initialHeight}
                fillHeight
                suspended={effectiveMode !== "preview"}
                onFillPrompt={handleFillPrompt}
                onError={pushError}
                onDiagnostics={setIssues}
              />
            </div>
            {effectiveMode === "code" && renderCode(true)}
          </div>
          {renderErrorBar(false)}
        </DialogContent>
      </Dialog>
    </TooltipProvider>
  );
});
