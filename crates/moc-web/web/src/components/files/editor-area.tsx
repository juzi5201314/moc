// 单文件编辑视图：面包屑 + 操作 + 内容视图，以及未保存关闭确认框。
// 内容按类型渲染：CodeMirror 文本编辑、Markdown 预览/源码、图片/音视频、
// 二进制卡片、截断只读、artifact 日志 ANSI、计划文件走 PlanReview。

import {
  AlertTriangleIcon,
  ChevronRightIcon,
  CodeIcon,
  CopyIcon,
  DownloadIcon,
  ExternalLinkIcon,
  EyeIcon,
  FileIcon,
  RotateCcwIcon,
  SaveIcon,
  WrapTextIcon,
} from "lucide-react";
import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { MessageResponse } from "@/components/ai-elements/message";
import { WidgetFrame } from "@/components/ai-elements/widget-card";
import type { Findings } from "@/components/ai-elements/widget-diagnostics";
import { buildStandaloneHtml, readWidgetTokens } from "@/components/ai-elements/widget-document";
import { isWidgetArtifactUri, sanitizeFilename } from "@/components/ai-elements/widget-fence";
import { appendWidgetPrompt, WidgetRepair } from "@/components/ai-elements/widget-repair";
import { Ansi } from "@/components/common/ansi";
import { FileImage, isImageFile } from "@/components/common/file-image";
import { IconButton } from "@/components/common/icon-button";
import { MarkdownOutline } from "@/components/common/markdown-outline";
import {
  MarkdownReader,
  type ReadingArea,
  useReadingArea,
} from "@/components/common/markdown-reader";
import { MarkdownFileContext } from "@/components/common/markdown-refs";
import { ReadingSelection } from "@/components/common/markdown-selection";
import { Button } from "@/components/ui/button";
import { artifactKindOf, resolveArtifactTitle } from "@/lib/artifacts";
import type { FileTarget } from "@/lib/file-target";
import { useI18n, useT } from "@/lib/i18n";
import { isSketchArtifactUri } from "@/lib/sketch-uri";
import { useIsDark } from "@/lib/use-dark";
import { cn, formatBytes } from "@/lib/utils";
import { rawFileUrl } from "@/lib/web-api";
import type { PlanAction, PlanInfo, PlanReviewAction, SessionEngine } from "@/protocol/types";
import { approvePlan } from "@/store/actions";
import {
  ensureFileLoaded,
  type FileRoot,
  hasFileEdits,
  type OpenFile,
  reloadFromDisk,
  saveFile,
  setDraft,
  switchFileTab,
  targetKey,
  useFiles,
} from "@/store/files";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";

// CodeMirror、矢量画板预览与计划审阅（含 react-markdown）均按需懒加载，不进首屏主包。
const CodeEditor = lazy(() =>
  import("./codemirror-editor").then((module) => ({ default: module.CodeMirrorEditor })),
);
const LazySketchPreviewView = lazy(() =>
  import("@/components/ai-elements/sketch-card").then((module) => ({
    default: module.SketchPreviewView,
  })),
);
const LazyPlanReview = lazy(() =>
  import("@/components/plan/plan-review").then((module) => ({ default: module.PlanReview })),
);

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 单文件面板标签视图：从持久化恢复时自动懒加载文件内容。 */
export function FileTabView({ sessionId, target }: { sessionId: string; target: FileTarget }) {
  const t = useT();
  const key = targetKey(target);
  const tab = useFiles((state) =>
    state.bySession[sessionId]?.tabs.find((item) => targetKey(item.target) === key),
  );
  const isDraft = sessionId === "draft-session";
  const draft = useSessions((state) => state.draftSession);
  const cwd = useTranscript((state) =>
    isDraft ? draft?.cwd : state.bySession[sessionId]?.info.cwd,
  );
  const workspaceRoot: FileRoot | null = cwd ? { kind: "workspace", cwd } : null;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 按稳定 key 触发懒加载，避免 target 对象引用抖动
  useEffect(() => {
    ensureFileLoaded(sessionId, target);
  }, [sessionId, key]);

  if (!tab) {
    return <p className="px-4 py-6 text-xs text-text-tertiary">{t("common.loading")}</p>;
  }

  return <FileView sessionId={sessionId} tab={tab} workspaceRoot={workspaceRoot} />;
}

/** 面包屑：路径段用细箭头分隔，前段淡、末段正文色，过长时从左侧截掉。 */
function Breadcrumb({ path }: { path: string }) {
  const parts = path.split("/").filter(Boolean);
  return (
    <span
      title={path}
      className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden text-xs text-muted-foreground"
    >
      {parts.map((part, index) => {
        const last = index === parts.length - 1;
        return (
          <span
            // biome-ignore lint/suspicious/noArrayIndexKey: 路径段可重名，顺序即身份
            key={index}
            className={cn("flex min-w-0 items-center gap-0.5", last ? "shrink-0" : "shrink")}
          >
            {index > 0 && <ChevronRightIcon className="size-3 shrink-0 text-text-tertiary" />}
            <span className={cn("truncate", last && "text-foreground")}>{part}</span>
          </span>
        );
      })}
    </span>
  );
}

function tabTitle(tab: OpenFile): string {
  const raw = tab.target.kind === "fs" ? tab.target.path : tab.target.uri;
  return raw.split("/").filter(Boolean).at(-1) ?? raw;
}

function FileView({
  sessionId,
  tab,
  workspaceRoot,
}: {
  sessionId: string;
  tab: OpenFile;
  workspaceRoot: FileRoot | null;
}) {
  const t = useT();
  const dark = useIsDark();
  const locale = useI18n((state) => state.locale);
  const key = targetKey(tab.target);
  const dirty = hasFileEdits(tab);
  const [wrap, setWrap] = useState(false);
  const [markdownPreview, setMarkdownPreview] = useState(tab.line === undefined);
  const scrollRef = useRef<HTMLDivElement>(null);
  const readingArea = useReadingArea(scrollRef);
  const [widgetPreview, setWidgetPreview] = useState(true);
  const [sketchPreview, setSketchPreview] = useState(true);
  const [widgetReloadNonce, setWidgetReloadNonce] = useState(0);
  const [widgetError, setWidgetError] = useState<string | null>(null);
  const [widgetIssues, setWidgetIssues] = useState<Findings>([]);
  const isMarkdown = tabTitle(tab).toLowerCase().endsWith(".md");
  const isResource = tab.target.kind === "resource";
  // 仅对会话私有产物 `artifact://widgets/*.html` 开启沙盒实时预览，工作区普通 HTML 保持源码视图。
  const isWidgetHtml = tab.target.kind === "resource" && isWidgetArtifactUri(tab.target.uri);
  const isSketchJson = tab.target.kind === "resource" && isSketchArtifactUri(tab.target.uri);
  const userArtifactUri =
    tab.target.kind === "resource" && artifactKindOf(tab.target.uri) ? tab.target.uri : null;
  const userArtifactKind = userArtifactUri ? artifactKindOf(userArtifactUri) : null;
  const plans = useTranscript((state) => state.bySession[sessionId]?.plans);
  const readOnly = useTranscript((state) => Boolean(state.bySession[sessionId]?.readOnly));
  const widgetFence = useTranscript((state) =>
    isWidgetHtml && tab.target.kind === "resource"
      ? state.artifactTitles[sessionId]?.[tab.target.uri]
      : undefined,
  );
  const resourceTitle = useFiles((state) =>
    userArtifactUri ? state.bySession[sessionId]?.resourceTitles?.[userArtifactUri] : undefined,
  );
  const artifactFenceTitle = useTranscript((state) =>
    userArtifactUri && (userArtifactKind === "widget" || userArtifactKind === "sketch")
      ? state.artifactTitles[sessionId]?.[userArtifactUri]?.widgetFenceTitle
      : undefined,
  );
  const artifactLinkLabel = useTranscript((state) =>
    userArtifactUri && userArtifactKind && userArtifactKind !== "plan"
      ? state.artifactTitles[sessionId]?.[userArtifactUri]?.linkLabel
      : undefined,
  );
  const artifactWriteTitle = useTranscript((state) =>
    userArtifactUri && userArtifactKind && userArtifactKind !== "plan"
      ? state.artifactTitles[sessionId]?.[userArtifactUri]?.writeTitle
      : undefined,
  );

  useLayoutEffect(() => {
    if (tab.heading) setMarkdownPreview(true);
    else if (tab.line !== undefined && tab.lineNonce > 0) setMarkdownPreview(false);
  }, [tab.heading, tab.line, tab.lineNonce]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 切换文件、内容更新或手动重置时清掉旧报错
  useEffect(() => {
    setWidgetError(null);
  }, [key, tab.content, widgetReloadNonce]);

  const breadcrumb =
    tab.target.kind === "fs"
      ? workspaceRoot?.kind === "workspace" && tab.target.path.startsWith(workspaceRoot.cwd)
        ? tab.target.path.slice(workspaceRoot.cwd.length + 1)
        : tab.target.path
      : tab.target.uri;

  const planFile =
    isResource && tab.target.kind === "resource" && tab.target.uri.match(/^local:\/\/(.+)\.md$/);
  const plan = planFile ? plans?.find((item) => item.plan_id === planFile[1]) : undefined;

  if (plan) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <PlanPane
          sessionId={sessionId}
          plan={plan}
          currentTarget={tab.target}
          line={tab.line}
          lineNonce={tab.lineNonce}
        />
      </div>
    );
  }

  const resolvedArtifactTitle = userArtifactUri
    ? resolveArtifactTitle({
        uri: userArtifactUri,
        name: tabTitle(tab),
        kind: userArtifactKind ?? undefined,
        backendTitle: resourceTitle ?? artifactWriteTitle,
        content: tab.content,
        widgetFenceTitle: artifactFenceTitle,
        linkLabel: artifactLinkLabel,
      })
    : null;

  // 矢量画板预览自带统一 h-10 顶栏（自然语言标题 + 尺寸 + 编辑/风格/导出/查看源码），避免双头部叠堆。
  if (
    isSketchJson &&
    sketchPreview &&
    !tab.loading &&
    !tab.error &&
    !tab.truncated &&
    tab.target.kind === "resource"
  ) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <Suspense
          fallback={<p className="px-4 py-6 text-xs text-text-tertiary">{t("common.loading")}</p>}
        >
          <LazySketchPreviewView
            sessionId={sessionId}
            uri={tab.target.uri}
            content={tab.content ?? ""}
            title={resolvedArtifactTitle ?? undefined}
            onViewSource={() => setSketchPreview(false)}
          />
        </Suspense>
      </div>
    );
  }

  const copyPath = () => void navigator.clipboard.writeText(breadcrumb);
  const download = () => {
    if (tab.target.kind === "fs") window.open(rawFileUrl(tab.target.path, true), "_blank");
  };
  const exportWidgetHtml = () => {
    if (!tab.content) return;
    const widgetTitle = resolvedArtifactTitle ?? tabTitle(tab);
    const html = buildStandaloneHtml(tab.content, {
      title: widgetTitle,
      dark,
      tokens: readWidgetTokens(dark),
      lang: locale === "zh" ? "zh-CN" : "en",
      chrome: widgetFence?.widgetChrome,
      tailwind: widgetFence?.widgetTailwind,
    });
    const blob = new Blob([html], { type: "text/html;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = sanitizeFilename(widgetTitle);
    document.body.append(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
  };
  const fillPromptFromWidget = !readOnly
    ? (text: string): boolean => {
        appendWidgetPrompt(sessionId, text);
        toast.success(t("widget.prompt_filled"));
        return true;
      }
    : undefined;

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      {/* 头部：面向用户会话工件展示自然语言标题，普通工作区/内部文件展示路径面包屑 */}
      <div className="flex h-10 shrink-0 items-center gap-1.5 border-b border-border-subtle px-4">
        {resolvedArtifactTitle ? (
          <span
            title={resolvedArtifactTitle}
            className="min-w-0 flex-1 truncate text-sm font-medium text-foreground"
          >
            {resolvedArtifactTitle}
          </span>
        ) : (
          <Breadcrumb path={breadcrumb} />
        )}
        {dirty && (
          <Button size="xs" className="h-6" onClick={() => void saveFile(sessionId, key)}>
            <SaveIcon className="size-3.5" />
            {t("common.save")}
          </Button>
        )}
        {!(isWidgetHtml && widgetPreview) && (
          <IconButton label={t("sb.copy_path")} size="xs" onClick={copyPath}>
            <CopyIcon />
          </IconButton>
        )}
        {!isResource && (
          <IconButton label={t("fe.download")} size="xs" onClick={download}>
            <DownloadIcon />
          </IconButton>
        )}
        {isMarkdown && markdownPreview && !tab.loading && !tab.error && !tab.truncated && (
          <MarkdownOutline key={`${sessionId}:${key}`} area={readingArea} />
        )}
        {isMarkdown && (
          <IconButton
            label={markdownPreview ? t("fe.view_source") : t("fe.view_md")}
            size="xs"
            active={!markdownPreview}
            onClick={() => setMarkdownPreview((value) => !value)}
          >
            {markdownPreview ? <CodeIcon /> : <EyeIcon />}
          </IconButton>
        )}
        {isWidgetHtml && (
          <>
            {widgetPreview && tab.target.kind === "resource" && (
              <WidgetRepair
                issues={widgetIssues}
                src={tab.target.uri}
                fill={fillPromptFromWidget}
              />
            )}
            {widgetPreview && (
              <IconButton
                label={t("widget.reset")}
                size="xs"
                onClick={() => setWidgetReloadNonce((n) => n + 1)}
              >
                <RotateCcwIcon />
              </IconButton>
            )}
            <IconButton label={t("widget.export")} size="xs" onClick={exportWidgetHtml}>
              <DownloadIcon />
            </IconButton>
            <IconButton
              label={widgetPreview ? t("fe.view_source") : t("fe.view_widget")}
              size="xs"
              active={!widgetPreview}
              onClick={() => setWidgetPreview((value) => !value)}
            >
              {widgetPreview ? <CodeIcon /> : <EyeIcon />}
            </IconButton>
          </>
        )}
        {isSketchJson && (
          <IconButton
            label={sketchPreview ? t("fe.view_source") : t("sk.view_diagram")}
            size="xs"
            active={!sketchPreview}
            onClick={() => setSketchPreview((value) => !value)}
          >
            {sketchPreview ? <CodeIcon /> : <EyeIcon />}
          </IconButton>
        )}
        {!(isMarkdown && markdownPreview) &&
          !(isWidgetHtml && widgetPreview) &&
          !(isSketchJson && sketchPreview) &&
          tab.encoding !== "binary" && (
            <IconButton
              label={t("fe.wrap")}
              size="xs"
              active={wrap}
              onClick={() => setWrap((v) => !v)}
            >
              <WrapTextIcon />
            </IconButton>
          )}
      </div>

      {tab.error && dirty && <p className="px-4 py-2 text-xs text-destructive">{tab.error}</p>}
      {tab.diskConflict && (
        <div className="mx-3 mb-1 flex items-center gap-2 rounded-lg bg-warn/10 px-3 py-1.5 text-xs text-warn">
          <span className="min-w-0 flex-1">{t("fe.disk_changed")}</span>
          <button
            type="button"
            className="underline"
            onClick={() => void reloadFromDisk(sessionId, key)}
          >
            {t("fe.reload")}
          </button>
          <button
            type="button"
            className="underline"
            onClick={() => void saveFile(sessionId, key, true)}
          >
            {t("fe.overwrite")}
          </button>
        </div>
      )}

      <div ref={scrollRef} className="min-h-0 min-w-0 flex-1 overflow-auto">
        {isWidgetHtml && widgetPreview && !tab.loading && !tab.error && !tab.truncated ? (
          <div className="flex h-full min-h-0 flex-col">
            <div className="flex min-h-0 flex-1 flex-col p-3">
              <WidgetFrame
                code={tab.content ?? ""}
                title={resolvedArtifactTitle ?? tabTitle(tab)}
                reloadNonce={widgetReloadNonce}
                chrome={widgetFence?.widgetChrome}
                tailwind={widgetFence?.widgetTailwind}
                initialHeight={360}
                fillHeight
                onFillPrompt={fillPromptFromWidget}
                onError={setWidgetError}
                onDiagnostics={setWidgetIssues}
              />
            </div>
            {widgetError && (
              <div
                role="alert"
                className="flex shrink-0 items-center gap-1.5 border-t border-destructive/20 bg-destructive/6 px-3 py-2 text-xs text-destructive"
              >
                <AlertTriangleIcon className="size-3.5 shrink-0" />
                <span className="min-w-0 flex-1 truncate font-mono">{widgetError}</span>
              </div>
            )}
          </div>
        ) : (
          <ContentView
            sessionId={sessionId}
            tab={tab}
            wrap={wrap}
            markdownPreview={isMarkdown && markdownPreview}
            readingArea={readingArea}
            isResource={isResource}
            readOnly={readOnly}
          />
        )}
      </div>
    </div>
  );
}

function ContentView({
  sessionId,
  tab,
  wrap,
  markdownPreview,
  readingArea,
  isResource,
  readOnly,
}: {
  sessionId: string;
  tab: OpenFile;
  wrap: boolean;
  markdownPreview: boolean;
  readingArea: ReadingArea;
  isResource: boolean;
  readOnly: boolean;
}) {
  const t = useT();
  const key = targetKey(tab.target);
  if (tab.loading)
    return <p className="px-4 py-6 text-xs text-text-tertiary">{t("common.loading")}</p>;
  if (tab.error && !hasFileEdits(tab)) {
    return (
      <div className="flex flex-col items-start gap-2 px-4 py-6 text-xs">
        <p className="break-all text-destructive">{tab.error}</p>
        <Button size="xs" variant="secondary" onClick={() => void reloadFromDisk(sessionId, key)}>
          {t("common.retry")}
        </Button>
      </div>
    );
  }

  const target = tab.target;
  const name = tabTitle(tab).toLowerCase();
  const isJobLog = target.kind === "resource" && target.uri.startsWith("artifact://jobs/");

  // 二进制：图片 / 音视频原生标签 / pdf 与其它安静卡片。
  if (tab.encoding === "binary") {
    if (isImageFile(target)) {
      return (
        <div className="relative flex h-full flex-col items-center justify-center gap-2 p-4">
          {!readOnly && <span className="text-xs text-muted-foreground">{t("ic.hint")}</span>}
          <div className="moc-checkerboard flex max-w-full items-center justify-center rounded-xl p-2">
            <FileImage
              sessionId={sessionId}
              target={target}
              alt={tabTitle(tab)}
              selectable={!readOnly}
            />
          </div>
          <span className="text-xs text-text-tertiary">{formatBytes(tab.size)}</span>
        </div>
      );
    }
    if (target.kind === "fs") {
      const url = rawFileUrl(target.path);
      if (/\.(mp3|wav|ogg)$/.test(name)) {
        return (
          <MediaWrap>
            {/* biome-ignore lint/a11y/useMediaCaption: 工作区素材预览，无字幕轨 */}
            <audio controls src={url} className="w-full" />
          </MediaWrap>
        );
      }
      if (/\.(mp4|webm)$/.test(name)) {
        return (
          <MediaWrap>
            {/* biome-ignore lint/a11y/useMediaCaption: 工作区素材预览，无字幕轨 */}
            <video controls src={url} className="max-h-full max-w-full" />
          </MediaWrap>
        );
      }
      if (/\.pdf$/.test(name)) {
        return <BinaryCard size={tab.size} onOpen={() => window.open(url, "_blank")} pdf />;
      }
    }
    return <BinaryCard size={tab.size} />;
  }

  const text = hasFileEdits(tab) ? tab.draft : (tab.content ?? "");

  if (isJobLog) {
    return (
      <pre className="p-4 font-mono text-xs leading-5 whitespace-pre-wrap">
        <Ansi>{text}</Ansi>
      </pre>
    );
  }
  if (tab.truncated) {
    return (
      <div className="flex h-full flex-col">
        <div className="mx-3 mt-2 flex items-center gap-2 rounded-lg bg-muted px-3 py-1.5 text-xs text-muted-foreground">
          <span className="min-w-0 flex-1">{t("fe.too_large")}</span>
          {tab.target.kind === "fs" && (
            <button
              type="button"
              className="underline"
              onClick={() =>
                tab.target.kind === "fs" && window.open(rawFileUrl(tab.target.path, true), "_blank")
              }
            >
              {t("fe.download")}
            </button>
          )}
        </div>
        <pre className="min-h-0 flex-1 overflow-auto p-4 font-mono text-xs leading-5 whitespace-pre-wrap">
          {text}
        </pre>
      </div>
    );
  }
  if (markdownPreview) {
    return (
      <>
        <MarkdownReader
          key={`${sessionId}:${key}`}
          area={readingArea}
          fragment={tab.heading}
          className="mx-auto w-full max-w-3xl px-6 py-5"
        >
          <MarkdownFileContext.Provider value={target}>
            <MessageResponse sessionId={sessionId} mode="static">
              {text}
            </MessageResponse>
          </MarkdownFileContext.Provider>
        </MarkdownReader>
        <ReadingSelection
          key={`selection:${sessionId}:${key}`}
          area={readingArea}
          sessionId={sessionId}
        />
      </>
    );
  }
  return (
    <Suspense
      fallback={<p className="px-4 py-6 text-xs text-text-tertiary">{t("fe.loading_editor")}</p>}
    >
      <CodeEditor
        fileName={tabTitle(tab)}
        content={text}
        editable={!isResource}
        wrap={wrap}
        line={tab.line}
        lineNonce={tab.lineNonce}
        onChange={(draft: string) => setDraft(sessionId, key, draft)}
      />
    </Suspense>
  );
}

function MediaWrap({ children }: { children: React.ReactNode }) {
  return <div className="flex h-full items-center justify-center p-4">{children}</div>;
}

function BinaryCard({ size, onOpen, pdf }: { size: number; onOpen?: () => void; pdf?: boolean }) {
  const t = useT();
  return (
    <div className="flex h-full items-center justify-center p-6">
      <div className="flex flex-col items-center gap-2 rounded-xl bg-muted px-6 py-5 text-center">
        <FileIcon className="size-5 text-text-tertiary" />
        <p className="text-ui text-muted-foreground">
          {t("fe.binary", { size: formatBytes(size) })}
        </p>
        {pdf && (
          <Button size="xs" variant="secondary" className="h-7 px-2.5" onClick={onOpen}>
            <ExternalLinkIcon className="size-3.5" />
            {t("fe.open_tab")}
          </Button>
        )}
      </div>
    </div>
  );
}

/** 计划文件：复用 PlanReview 的审阅能力（approve / revise / 版本原地切换）。 */
function PlanPane({
  sessionId,
  plan,
  currentTarget,
  line,
  lineNonce,
}: {
  sessionId: string;
  plan: PlanInfo;
  currentTarget: FileTarget;
  line?: number;
  lineNonce: number;
}) {
  const t = useT();
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const act = async (
    action: PlanAction,
    executionEngine?: SessionEngine,
    executionModel?: string,
    acceptRisk?: PlanReviewAction,
  ) => {
    setBusy(true);
    setActionError(null);
    try {
      await approvePlan(
        sessionId,
        plan.plan_id,
        action,
        executionEngine,
        executionModel,
        acceptRisk,
      );
    } catch (error) {
      setActionError(errorText(error));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Suspense
      fallback={<p className="px-4 py-6 text-xs text-text-tertiary">{t("common.loading")}</p>}
    >
      <LazyPlanReview
        sessionId={sessionId}
        plan={plan}
        line={line}
        lineNonce={lineNonce}
        busy={busy}
        actionError={actionError}
        onAction={(_plan, action, executionEngine, executionModel, acceptRisk) =>
          void act(action, executionEngine, executionModel, acceptRisk)
        }
        onSelectVersion={(target) =>
          switchFileTab(sessionId, currentTarget, { kind: "resource", uri: target.path })
        }
      />
    </Suspense>
  );
}
