"use client";

import { cjk } from "@streamdown/cjk";
import type { UIMessage } from "ai";
import { ChevronLeftIcon, ChevronRightIcon } from "lucide-react";
import type { ComponentProps, ComponentType, HTMLAttributes, ReactElement } from "react";
import {
  createContext,
  memo,
  Suspense,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  type Components,
  type CustomRendererProps,
  defaultComponents,
  defaultRemarkPlugins,
  type MathPlugin,
  type PluginConfig,
  Streamdown,
  StreamdownContext,
  type StreamdownTranslations,
  useIsCodeFenceIncomplete,
} from "streamdown";

import { ErrorBoundary, lazyRetry } from "@/components/common/error-boundary";
import {
  MarkdownSvg,
  readableCode,
  ReadingCode,
  TableReader,
} from "@/components/common/markdown-blocks";
import {
  ChatReadingArea,
  MarkdownReader,
  MarkdownReading,
  ReadingHeading,
} from "@/components/common/markdown-reader";
import {
  createMarkdownAnchor,
  type MarkdownAnchorProps,
  MarkdownImage,
  MarkdownSessionContext,
  markdownRefRewrite,
  ValidatedInlineUriCode,
} from "@/components/common/markdown-refs";
import { MarkdownBreak } from "@/components/common/plain-lines";
import { Button } from "@/components/ui/button";
import { ButtonGroup, ButtonGroupText } from "@/components/ui/button-group";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "@/components/ui/tooltip";
import { type Locale, t, useI18n, useT } from "@/lib/i18n";
import { getLoadedMathPlugin, hasMathSyntax, loadMathPlugin } from "@/lib/streamdown-math";
import { codePlugin } from "@/lib/streamdown-plugins";
import { applyTableColumnMinWidths } from "@/lib/table-layout";
import { useIsDark } from "@/lib/use-dark";
import { cn } from "@/lib/utils";
import { StreamingSvg } from "./diagram-preview";
import { MermaidBlock } from "./mermaid-block";
import { SVG_ALLOWED_TAGS, liftSvgFences, readFigureTokens } from "./svg-figure";
import { WidgetCard } from "./widget-card";
import { splitMessageParts } from "./widget-fence";

// 矢量画板按需懒加载，避免 Excalidraw 与 elkjs 编译渲染引擎进入首屏主包。
const LazySketchCard = lazyRetry(() =>
  import("./sketch-card").then((module) => ({ default: module.SketchCard })),
);

function GuardedMermaidBlock(props: CustomRendererProps) {
  return (
    <ErrorBoundary variant="inline" scope="artifact:mermaid" resetKeys={[props.code]}>
      <MermaidBlock {...props} />
    </ErrorBoundary>
  );
}

export type MessageProps = HTMLAttributes<HTMLDivElement> & {
  from: UIMessage["role"];
};

export const Message = ({ className, from, ...props }: MessageProps) => (
  <div
    className={cn(
      "group flex w-full max-w-[95%] flex-col gap-2",
      from === "user" ? "is-user ml-auto justify-end" : "is-assistant",
      className,
    )}
    {...props}
  />
);

export type MessageContentProps = HTMLAttributes<HTMLDivElement>;

export const MessageContent = ({ children, className, ...props }: MessageContentProps) => (
  <div
    className={cn(
      "is-user:dark flex w-fit min-w-0 max-w-full flex-col gap-2 overflow-hidden text-sm",
      "group-[.is-user]:ml-auto group-[.is-user]:rounded-lg group-[.is-user]:bg-secondary group-[.is-user]:px-4 group-[.is-user]:py-3 group-[.is-user]:text-foreground",
      "group-[.is-assistant]:text-foreground",
      className,
    )}
    {...props}
  >
    {children}
  </div>
);

export type MessageActionsProps = ComponentProps<"div">;

export const MessageActions = ({ className, children, ...props }: MessageActionsProps) => (
  <div className={cn("flex items-center gap-1", className)} {...props}>
    {children}
  </div>
);

export type MessageActionProps = ComponentProps<typeof Button> & {
  tooltip?: string;
  label?: string;
};

export const MessageAction = ({
  tooltip,
  children,
  label,
  variant = "ghost",
  size = "icon-sm",
  ...props
}: MessageActionProps) => {
  const button = (
    <Button size={size} type="button" variant={variant} {...props}>
      {children}
      <span className="sr-only">{label || tooltip}</span>
    </Button>
  );

  if (tooltip) {
    return (
      <TooltipProvider>
        <Tooltip>
          <TooltipTrigger asChild>{button}</TooltipTrigger>
          <TooltipContent>
            <p>{tooltip}</p>
          </TooltipContent>
        </Tooltip>
      </TooltipProvider>
    );
  }

  return button;
};

interface MessageBranchContextType {
  currentBranch: number;
  totalBranches: number;
  goToPrevious: () => void;
  goToNext: () => void;
  branches: ReactElement[];
  setBranches: (branches: ReactElement[]) => void;
}

const MessageBranchContext = createContext<MessageBranchContextType | null>(null);

const useMessageBranch = () => {
  const context = useContext(MessageBranchContext);

  if (!context) {
    throw new Error("MessageBranch components must be used within MessageBranch");
  }

  return context;
};

export type MessageBranchProps = HTMLAttributes<HTMLDivElement> & {
  defaultBranch?: number;
  onBranchChange?: (branchIndex: number) => void;
};

export const MessageBranch = ({
  defaultBranch = 0,
  onBranchChange,
  className,
  ...props
}: MessageBranchProps) => {
  const [currentBranch, setCurrentBranch] = useState(defaultBranch);
  const [branches, setBranches] = useState<ReactElement[]>([]);

  const handleBranchChange = useCallback(
    (newBranch: number) => {
      setCurrentBranch(newBranch);
      onBranchChange?.(newBranch);
    },
    [onBranchChange],
  );

  const goToPrevious = useCallback(() => {
    const newBranch = currentBranch > 0 ? currentBranch - 1 : branches.length - 1;
    handleBranchChange(newBranch);
  }, [currentBranch, branches.length, handleBranchChange]);

  const goToNext = useCallback(() => {
    const newBranch = currentBranch < branches.length - 1 ? currentBranch + 1 : 0;
    handleBranchChange(newBranch);
  }, [currentBranch, branches.length, handleBranchChange]);

  const contextValue = useMemo<MessageBranchContextType>(
    () => ({
      branches,
      currentBranch,
      goToNext,
      goToPrevious,
      setBranches,
      totalBranches: branches.length,
    }),
    [branches, currentBranch, goToNext, goToPrevious],
  );

  return (
    <MessageBranchContext.Provider value={contextValue}>
      <div className={cn("grid w-full gap-2 [&>div]:pb-0", className)} {...props} />
    </MessageBranchContext.Provider>
  );
};

export type MessageBranchContentProps = HTMLAttributes<HTMLDivElement>;

export const MessageBranchContent = ({ children, ...props }: MessageBranchContentProps) => {
  const { currentBranch, setBranches, branches } = useMessageBranch();
  const childrenArray = useMemo(
    () => (Array.isArray(children) ? children : [children]),
    [children],
  );

  useEffect(() => {
    if (branches.length !== childrenArray.length) {
      setBranches(childrenArray);
    }
  }, [childrenArray, branches, setBranches]);

  return childrenArray.map((branch, index) => (
    <div
      className={cn(
        "grid gap-2 overflow-hidden [&>div]:pb-0",
        index === currentBranch ? "block" : "hidden",
      )}
      key={branch.key}
      {...props}
    >
      {branch}
    </div>
  ));
};

export type MessageBranchSelectorProps = ComponentProps<typeof ButtonGroup>;

export const MessageBranchSelector = ({ className, ...props }: MessageBranchSelectorProps) => {
  const { totalBranches } = useMessageBranch();

  if (totalBranches <= 1) {
    return null;
  }

  return (
    <ButtonGroup
      className={cn(
        "[&>*:not(:first-child)]:rounded-l-md [&>*:not(:last-child)]:rounded-r-md",
        className,
      )}
      orientation="horizontal"
      {...props}
    />
  );
};

export type MessageBranchPreviousProps = ComponentProps<typeof Button>;

export const MessageBranchPrevious = ({ children, ...props }: MessageBranchPreviousProps) => {
  const { goToPrevious, totalBranches } = useMessageBranch();
  const t = useT();

  return (
    <Button
      aria-label={t("msg.prev_branch")}
      disabled={totalBranches <= 1}
      onClick={goToPrevious}
      size="icon-sm"
      type="button"
      variant="ghost"
      {...props}
    >
      {children ?? <ChevronLeftIcon size={14} />}
    </Button>
  );
};

export type MessageBranchNextProps = ComponentProps<typeof Button>;

export const MessageBranchNext = ({ children, ...props }: MessageBranchNextProps) => {
  const { goToNext, totalBranches } = useMessageBranch();
  const t = useT();

  return (
    <Button
      aria-label={t("msg.next_branch")}
      disabled={totalBranches <= 1}
      onClick={goToNext}
      size="icon-sm"
      type="button"
      variant="ghost"
      {...props}
    >
      {children ?? <ChevronRightIcon size={14} />}
    </Button>
  );
};

export type MessageBranchPageProps = HTMLAttributes<HTMLSpanElement>;

export const MessageBranchPage = ({ className, ...props }: MessageBranchPageProps) => {
  const { currentBranch, totalBranches } = useMessageBranch();

  return (
    <ButtonGroupText
      className={cn("border-none bg-transparent text-muted-foreground shadow-none", className)}
      {...props}
    >
      {currentBranch + 1} of {totalBranches}
    </ButtonGroupText>
  );
};

// 代码高亮用 GitHub 同款浅/深主题，深色由 `.dark` 祖先切换；
// mermaid 走自定义渲染器（内联静态图 + 全屏预览）；math 按正文是否含公式定界符懒加载。
export const streamdownPlugins: PluginConfig = {
  cjk,
  code: codePlugin,
  renderers: [{ language: "mermaid", component: GuardedMermaidBlock }],
};

let streamdownPluginsWithMath: PluginConfig | null = null;
function getPluginsWithMath(math: MathPlugin): PluginConfig {
  if (!streamdownPluginsWithMath || streamdownPluginsWithMath.math !== math) {
    streamdownPluginsWithMath = { ...streamdownPlugins, math };
  }
  return streamdownPluginsWithMath;
}

// GitHub 观感：代码块只留复制按钮，表格不带复制/下载工具条。
export const streamdownControls = {
  code: { copy: true, download: false },
  table: false,
} as const;

// 每种语言一份稳定对象：Streamdown 把文案放进 context，引用不变才不触发子块重渲染。
const streamdownTranslations = new Map<Locale, Partial<StreamdownTranslations>>();

/** streamdown 内置控件的文案随界面语言切换；只覆盖当前配置会露出的几项。 */
export function useStreamdownTranslations(): Partial<StreamdownTranslations> {
  const locale = useI18n((state) => state.locale);
  let translations = streamdownTranslations.get(locale);
  if (!translations) {
    translations = {
      copyCode: t("msg.copy_code"),
      copied: t("th.copied"),
      downloadImage: t("msg.download_image"),
      imageNotAvailable: t("msg.image_unavailable"),
    };
    streamdownTranslations.set(locale, translations);
  }
  return translations;
}

export type MessageResponseProps = ComponentProps<typeof Streamdown> & {
  /** 仅对话中独立展示的助手正文注册阅读区域，排除工作段、思考及工具预览。 */
  readingId?: string;
  /** 仅主对话助手正文开启内嵌交互组件渲染，防止文件预览或工具预览执行脚本。 */
  allowWidgets?: boolean;
  /** 仅主对话助手正文开启内嵌矢量画板渲染。 */
  allowSketches?: boolean;
  /** 所属会话 ID，供组件运行报错「发给助手修复」填入输入框与画板版本回传。 */
  sessionId?: string;
};

// remarkPlugins prop 是整体替换默认列表，GFM/代码元信息必须显式保留。
const messageRemarkPlugins = [...Object.values(defaultRemarkPlugins), markdownRefRewrite];

const BuiltinAnchor = defaultComponents.a as ComponentType<MarkdownAnchorProps>;
const BuiltinCode = defaultComponents.code;
const MarkdownAnchor = createMarkdownAnchor(BuiltinAnchor) as NonNullable<Components["a"]>;

const MarkdownCode: NonNullable<Components["code"]> = (props) => {
  const reading = useContext(MarkdownReading);
  const incomplete = useIsCodeFenceIncomplete();
  if ("data-block" in props) {
    const language = /\blanguage-(\S+)/.exec(props.className ?? "")?.[1];
    if (incomplete && language?.toLowerCase() === "svg") {
      return <StreamingSvg code={typeof props.children === "string" ? props.children : ""} />;
    }
    const code = reading && readableCode(props.children, props.className);
    if (code !== null) return <ReadingCode code={code} language={language} />;
    return BuiltinCode ? <BuiltinCode {...props} /> : <code {...props} />;
  }
  const fallback = BuiltinCode ? <BuiltinCode {...props} /> : <code {...props} />;
  return <ValidatedInlineUriCode fallback={fallback}>{props.children}</ValidatedInlineUriCode>;
};

const TABLE_STICK_THRESHOLD = 8;

type MarkdownTableProps = ComponentProps<"table"> & { node?: unknown };

type TableFadeState = {
  moreBelow: boolean;
  bottom: number;
  right: number;
};

const INITIAL_TABLE_FADE: TableFadeState = { moreBelow: false, bottom: 0, right: 0 };

function normalizeTableMaxHeight(value: number | string | undefined): string | undefined {
  if (value === undefined || value === 0 || value === Number.POSITIVE_INFINITY) return undefined;
  if (typeof value === "number") {
    return Number.isFinite(value) && value > 0 ? `${value}px` : undefined;
  }
  if (value === "0" || value === "none" || value === "Infinity") return undefined;
  return value;
}

function tablePropsEqual(prev: MarkdownTableProps, next: MarkdownTableProps): boolean {
  const keys = Object.keys(prev) as (keyof MarkdownTableProps)[];
  if (keys.length !== Object.keys(next).length) return false;
  for (const key of keys) {
    if (key !== "node" && !Object.is(prev[key], next[key])) return false;
  }
  return true;
}

/**
 * 可滚动 Markdown 表格：保留 Streamdown 的限高与流式贴底逻辑，
 * 下方仍有未露出的行时在可视区底缘叠加渐隐提示，滚到底部或表格未溢出时自动隐去。
 */
const MarkdownTable = memo(
  ({ children, className, node: _node, ...props }: MarkdownTableProps) => {
    const { isAnimating, tableMaxHeight } = useContext(StreamdownContext);
    const reading = useContext(MarkdownReading);
    const maxHeight = normalizeTableMaxHeight(tableMaxHeight);
    const scrollRef = useRef<HTMLDivElement>(null);
    const tableRef = useRef<HTMLTableElement>(null);
    const stickToBottomRef = useRef(true);
    const wasAnimatingRef = useRef(false);
    const [fade, setFade] = useState<TableFadeState>(INITIAL_TABLE_FADE);

    const updateFade = useCallback(() => {
      const el = scrollRef.current;
      if (!el || !maxHeight) {
        setFade((prev) => (prev.moreBelow ? INITIAL_TABLE_FADE : prev));
        return;
      }
      const remaining = el.scrollHeight - el.scrollTop - el.clientHeight;
      const moreBelow = remaining > 1;
      // 避开原生占位滚动条，使渐隐紧贴表格可视内容底缘且不遮挡横向/纵向滑块。
      const bottom = Math.max(0, el.offsetHeight - el.clientHeight);
      const right = Math.max(0, el.offsetWidth - el.clientWidth);
      setFade((prev) =>
        prev.moreBelow === moreBelow && prev.bottom === bottom && prev.right === right
          ? prev
          : { moreBelow, bottom, right },
      );
    }, [maxHeight]);

    useEffect(() => {
      const scrollEl = scrollRef.current;
      const tableEl = tableRef.current;
      if (!scrollEl || !maxHeight) return;
      const onScroll = () => {
        const remaining = scrollEl.scrollHeight - scrollEl.scrollTop - scrollEl.clientHeight;
        stickToBottomRef.current = remaining < TABLE_STICK_THRESHOLD;
        updateFade();
      };
      scrollEl.addEventListener("scroll", onScroll, { passive: true });
      if (typeof ResizeObserver === "undefined") {
        return () => scrollEl.removeEventListener("scroll", onScroll);
      }
      const observer = new ResizeObserver(updateFade);
      observer.observe(scrollEl);
      if (tableEl) observer.observe(tableEl);
      return () => {
        scrollEl.removeEventListener("scroll", onScroll);
        observer.disconnect();
      };
    }, [maxHeight, updateFade]);

    // 首帧绘制前同步写入列宽下限并测量溢出，避免闪现挤压或无虚化；流式新增行且未手动上滚时保持贴底。
    // biome-ignore lint/correctness/useExhaustiveDependencies: 表格子内容变化后需重算列宽与溢出
    useLayoutEffect(() => {
      if (tableRef.current) {
        applyTableColumnMinWidths(tableRef.current);
      }
      if (isAnimating !== wasAnimatingRef.current) {
        stickToBottomRef.current = true;
        wasAnimatingRef.current = isAnimating;
      }
      const el = scrollRef.current;
      if (el && maxHeight && isAnimating && stickToBottomRef.current) {
        el.scrollTop = el.scrollHeight;
      }
      updateFade();
    }, [children, isAnimating, maxHeight, updateFade]);

    return (
      <div data-streamdown="table-wrapper">
        <div
          ref={scrollRef}
          data-streamdown="table-scroll"
          data-capped={maxHeight ? "true" : undefined}
          style={maxHeight ? { maxHeight } : undefined}
        >
          <table ref={tableRef} data-streamdown="table" className={className} {...props}>
            {children}
          </table>
        </div>
        {reading && <TableReader tableRef={tableRef}>{children}</TableReader>}
        {maxHeight && (
          <div
            aria-hidden="true"
            data-streamdown="table-fade"
            data-visible={fade.moreBelow ? "true" : "false"}
            style={{ bottom: fade.bottom, right: fade.right }}
          />
        )}
      </div>
    );
  },
  tablePropsEqual,
);

MarkdownTable.displayName = "MarkdownTable";

const messageComponents: Components = {
  a: MarkdownAnchor,
  img: MarkdownImage,
  svg: MarkdownSvg,
  code: MarkdownCode,
  br: MarkdownBreak,
  table: MarkdownTable,
};

const readingHeading = (
  tag: "h1" | "h2" | "h3" | "h4" | "h5" | "h6",
): NonNullable<Components["h1"]> =>
  ({ node: _node, ...props }) => (
    <ReadingHeading as={tag} data-streamdown={`heading-${tag[1]}`} {...props} />
  );

const readingComponents: Components = {
  ...messageComponents,
  h1: readingHeading("h1"),
  h2: readingHeading("h2"),
  h3: readingHeading("h3"),
  h4: readingHeading("h4"),
  h5: readingHeading("h5"),
  h6: readingHeading("h6"),
};

export const MessageResponse = memo(
  ({
    className,
    children,
    readingId,
    allowWidgets = false,
    allowSketches = false,
    sessionId,
    isAnimating,
    tableMaxHeight = 0,
    ...props
  }: MessageResponseProps) => {
    const chatArea = useContext(ChatReadingArea);
    const reader = useContext(MarkdownReading);
    const reading = reader || (readingId && chatArea);
    const dark = useIsDark();
    const translations = useStreamdownTranslations();
    const tokens = useMemo(() => readFigureTokens(dark), [dark]);
    const needsMath = useMemo(() => hasMathSyntax(children), [children]);
    const [mathPlugin, setMathPlugin] = useState<MathPlugin | null>(() =>
      needsMath ? getLoadedMathPlugin() : null,
    );
    useEffect(() => {
      if (!needsMath || mathPlugin) return;
      let active = true;
      void loadMathPlugin().then((plugin) => {
        if (active && plugin) setMathPlugin(plugin);
      });
      return () => {
        active = false;
      };
    }, [needsMath, mathPlugin]);
    const activePlugins = useMemo(
      () => (mathPlugin ? getPluginsWithMath(mathPlugin) : streamdownPlugins),
      [mathPlugin],
    );
    const parts = useMemo(
      () =>
        (allowWidgets || allowSketches) && typeof children === "string"
          ? splitMessageParts(children, { allowWidgets, allowSketches })
          : null,
      [allowWidgets, allowSketches, children],
    );

    const renderMarkdown = (
      content: ComponentProps<typeof Streamdown>["children"],
      animating?: boolean,
      key?: string,
      extraClassName?: string,
    ) => {
      const source = typeof content === "string" ? liftSvgFences(content, tokens) : content;
      return (
        <Streamdown
          key={key}
          allowedTags={SVG_ALLOWED_TAGS}
          className={cn("moc-prose size-full", extraClassName)}
          components={reading ? readingComponents : messageComponents}
          controls={streamdownControls}
          codeBlockMaxHeight={reading ? 0 : undefined}
          isAnimating={animating}
          lineNumbers={false}
          plugins={activePlugins}
          remarkPlugins={messageRemarkPlugins}
          tableMaxHeight={tableMaxHeight}
          translations={translations}
          {...props}
        >
          {source}
        </Streamdown>
      );
    };

    const content = !parts ? (
      renderMarkdown(children, isAnimating, undefined, className)
    ) : parts.length === 1 && parts[0].kind === "markdown" ? (
      renderMarkdown(parts[0].text, isAnimating, undefined, className)
    ) : (
      <div data-md-parts="" className={cn("flex w-full min-w-0 flex-col gap-3", className)}>
        {parts.map((part, index) =>
          part.kind === "markdown" ? (
            renderMarkdown(
              part.text,
              Boolean(isAnimating) && index === parts.length - 1,
              `md-${index}`,
            )
          ) : part.kind === "sketch" ? (
            <ErrorBoundary
              key={`sketch-${part.index}`}
              variant="inline"
              scope="artifact:sketch"
              resetKeys={[part.code, part.src, sessionId]}
            >
              <Suspense fallback={null}>
                <LazySketchCard
                  code={part.code}
                  title={part.title}
                  src={part.src}
                  srcError={part.srcError}
                  style={part.style}
                  complete={part.complete}
                  sessionId={sessionId}
                />
              </Suspense>
            </ErrorBoundary>
          ) : (
            <ErrorBoundary
              key={`widget-${part.index}`}
              variant="inline"
              scope="artifact:widget"
              resetKeys={[part.code, part.src, sessionId]}
            >
              <WidgetCard
                position={readingId ? { message: readingId, fence: part.index + 1 } : undefined}
                code={part.code}
                title={part.title}
                height={part.height}
                src={part.src}
                srcError={part.srcError}
                chrome={part.chrome}
                tailwind={part.tailwind}
                complete={part.complete}
                sessionId={sessionId}
              />
            </ErrorBoundary>
          ),
        )}
      </div>
    );

    return (
      <MarkdownSessionContext.Provider value={sessionId ?? null}>
        {readingId && chatArea ? (
          <MarkdownReader area={chatArea} messageId={readingId}>
            {content}
          </MarkdownReader>
        ) : (
          content
        )}
      </MarkdownSessionContext.Provider>
    );
  },
  (prevProps, nextProps) =>
    prevProps.children === nextProps.children &&
    prevProps.isAnimating === nextProps.isAnimating &&
    prevProps.mode === nextProps.mode &&
    prevProps.allowWidgets === nextProps.allowWidgets &&
    prevProps.allowSketches === nextProps.allowSketches &&
    prevProps.sessionId === nextProps.sessionId &&
    prevProps.readingId === nextProps.readingId &&
    prevProps.tableMaxHeight === nextProps.tableMaxHeight,
);

MessageResponse.displayName = "MessageResponse";

export type MessageToolbarProps = ComponentProps<"div">;

export const MessageToolbar = ({ className, children, ...props }: MessageToolbarProps) => (
  <div className={cn("mt-4 flex w-full items-center justify-between gap-4", className)} {...props}>
    {children}
  </div>
);
