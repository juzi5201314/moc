// 执行轨迹：思考、工具、命令逐行排列。正文按显示档位（隐藏 / 简略 / 完整，见 lib/tool-view.ts）露出；
// 点标题切换完整正文和收起形态，流式思考手动收起时只留标题，结束后非隐藏档保留单行预览。全局档位一变，行按新档位重建。

import {
  AlertTriangleIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CircleXIcon,
  CodeXmlIcon,
  DatabaseIcon,
  FileCode2Icon,
  FileTextIcon,
  ForwardIcon,
  ImageIcon,
  Loader2Icon,
  type LucideIcon,
  PencilIcon,
} from "lucide-react";
import { memo, type ReactNode, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { MessageResponse } from "@/components/ai-elements/message";
import {
  FullHistoryText,
  FullHistoryTool,
  HistoryReadStatus,
  hasDeferredTool,
} from "@/components/chat/history-content";
import { ImagePreview } from "@/components/chat/image-preview-dialog";
import { FOLD_HEIGHT_LIMIT, FoldPanel, StreamRow } from "@/components/chat/live-focus-label";
import { ThreadWindow, useThreadRowState } from "@/components/chat/thread-window";
import { NoticeScope, toolBody, useAncestorNotices } from "@/components/chat/tool-views";
import { PlainLines } from "@/components/common/plain-lines";
import { DiffStat, diffStats } from "@/components/panels/diff-file";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { HoverCard, HoverCardContent, HoverCardTrigger } from "@/components/ui/hover-card";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useHasTooltipProvider,
} from "@/components/ui/tooltip";
import {
  artifactKindOf,
  basenameOfUri,
  classifyArtifact,
  isSessionArtifactPath,
  resolveToolArtifact,
  toolArtifactUri,
  type VisualArtifactKind,
} from "@/lib/artifacts";
import { parseLinkTarget } from "@/lib/file-target";
import { clockTime, formatDuration } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import { imageSrc } from "@/lib/image-attachments";
import {
  jobActive,
  jobFailed,
  jobLabel,
  jobRunState,
  jobStatusClass,
  jobStatusLabel,
  jobUnexpectedPersistentExit,
} from "@/lib/job-view";
import {
  type ActivityItem,
  BRIEF_BODY_ROWS,
  BRIEF_THINKING_ROWS,
  bodyPolicy,
  type ChildRow,
  type DetailLevel,
  type GroupSummary,
  groupActivity,
  groupChildReads,
  headLines,
  type PreferBuiltinHint,
  parseArgs,
  parseMessageReceipts,
  parseSpawnedAgents,
  preferBuiltinHint,
  type ToolWarningItem,
  toggledLevel,
  toolDisplayName,
  toolExpandable,
  toolFailed,
  toolFailureText,
  toolGroupSummary,
  toolGroupWarnings,
  toolHeadline,
  toolWarnings,
} from "@/lib/tool-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import { historyChildBlock } from "@/lib/transcript-model";
import { activitySnippet, isStreamingReasoning } from "@/lib/turn";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { HistoryFileStat, JobResult } from "@/protocol/types";
import { reanswerAsk } from "@/store/actions";
import { openFile, targetKey, useFiles } from "@/store/files";
import { HISTORY_CHILD_ROWS, useHistoryView } from "@/store/history-view";
import { usePanel } from "@/store/panel";
import { navigateToSubagent, rootSessionOf } from "@/store/panel-actions";
import { usePrefs } from "@/store/prefs";
import { sketchArtifactKey, useSketchArtifacts } from "@/store/sketch-artifacts";
import { useTranscript } from "@/store/transcript";
import { useWidgetArtifacts, widgetArtifactKey } from "@/store/widget-artifacts";

const keyedActivity = (item: { id: string }) => item.id;
const toolRowEstimate = (tool: ToolBlock) => 28 * (1 + Math.min(childCount(tool), 24));

/** 尾注里的耗时：与 TUI `labels::duration` 一致，不足 1 秒按毫秒展示。 */
function Duration({ ms }: { ms?: number }) {
  if (ms === undefined) return null;
  return <span className="text-2xs tabular-nums text-text-tertiary">{formatDuration(ms)}</span>;
}

function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active]);
  return now;
}

/**
 * 折叠钉住的标题时把它滚回视口顶端：否则正文收起后标题的原位远在视口之上，视口落到无关内容。
 * 标题是父容器首个子元素，比父容器顶缘低即为钉住；scroll-margin 让出外层钉住标题的高度。
 */
export function toggleKeepingHeader(
  header: HTMLElement | null,
  collapsing: boolean,
  toggle: () => void,
) {
  const parent = header?.parentElement;
  const stuck =
    collapsing &&
    header != null &&
    parent != null &&
    header.getBoundingClientRect().top - parent.getBoundingClientRect().top > 0.5;
  toggle();
  if (stuck) requestAnimationFrame(() => header.scrollIntoView({ block: "start" }));
}

/** 标题行：动作 · [图标]对象 · 次级范围 · 尾注；可展开或直达打开时整行可点。 */
function RowHeader({
  verb,
  target,
  targetIcon,
  targetTitle,
  scope,
  failed,
  warn,
  suffix,
  action,
  indicator,
  interactive,
  open,
  pulse,
  sticky,
  inlineSuffix,
  atMs,
  onToggle,
  onTargetClick,
}: {
  /** 顶层活动的发生时刻：悬停时显示在正文列左侧槽。 */
  atMs?: number;
  verb: string;
  target?: string;
  /** 紧跟在动词后、对象文本前的轻量类型图标（行首不插图标，保证整列动词左缘对齐）。 */
  targetIcon?: ReactNode;
  /** 目标被缩写显示时（如文件只留文件名），悬停提示里的完整文本。 */
  targetTitle?: string;
  onTargetClick?: () => void;
  scope?: string;
  failed?: boolean;
  warn?: boolean;
  suffix?: ReactNode;
  action?: ReactNode;
  /** 紧跟尾注展示的静默微信号（如工具警告图标），保持左对齐视线流。 */
  indicator?: ReactNode;
  interactive: boolean;
  open: boolean;
  pulse?: boolean;
  /** 长块正文滚过顶缘后把标题钉在滚动容器顶部，随时可点回折叠；块尾处被下一块顶走。 */
  sticky?: boolean;
  /** 工具尾注紧跟摘要；其他活动保留右侧尾注。 */
  inlineSuffix?: boolean;
  onToggle: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const rowClickable = interactive || Boolean(onTargetClick);
  const targetLabel = targetIcon ? (
    <span className="inline-flex max-w-full min-w-0 items-center gap-1">
      {targetIcon}
      <span className="min-w-0 truncate">{target}</span>
    </span>
  ) : (
    target
  );
  const separateTargetButton = interactive && Boolean(onTargetClick);
  return (
    <div
      ref={ref}
      className={cn(
        // 参照 Devin：整行同一档 tertiary 灰、26px 行距，悬停整行提到 muted；「过程」标题保持 muted，高出一级。
        "group/row flex h-6.5 w-full min-w-0 items-center gap-1.5 rounded-md text-left text-ui text-text-tertiary transition-colors",
        rowClickable && "hover:text-muted-foreground",
        // 钉住时正文从行底滚过，需要不透明背景与层级；嵌套行不钉，避免多层叠头。
        // 位于已展开的「过程」内时，--moc-sticky-top 让出过程标题的高度，两级标题叠放不互相遮挡。
        sticky
          ? "sticky top-[var(--moc-sticky-top,0px)] z-10 scroll-mt-[var(--moc-sticky-top,0px)] bg-background"
          : "relative",
      )}
    >
      <button
        type="button"
        disabled={!rowClickable}
        aria-label={target ? `${verb} ${target}` : verb}
        aria-expanded={interactive ? open : undefined}
        title={separateTargetButton ? undefined : (targetTitle ?? target)}
        onClick={() => {
          if (interactive) {
            toggleKeepingHeader(ref.current, Boolean(sticky) && open, onToggle);
          } else {
            onTargetClick?.();
          }
        }}
        className={cn(
          "absolute inset-0 rounded-md",
          !interactive && onTargetClick && "cursor-pointer",
        )}
      />
      {/* 参照 Devin：时间落在正文列左外侧的固定槽，--moc-row-indent 抵消「过程」缩进让各级对齐；
          列外留白不足（主舞台 <56rem）时不显示，免得被裁切。 */}
      {atMs !== undefined && (
        <span className="pointer-events-none absolute right-full mr-[calc(var(--moc-row-indent,0px)+0.75rem)] hidden whitespace-nowrap text-2xs tabular-nums text-text-tertiary opacity-0 transition-opacity group-hover/row:opacity-100 @min-[56rem]:block">
          {clockTime(atMs)}
        </span>
      )}
      {/* 参照 Devin 活动日志：常态只留文字。失败只把动词染成 destructive，失败与警告详情由
          尾注后的徽标承载，行首不插图标，整列动词左缘保持对齐。 */}
      <span
        className={cn(
          "shrink-0",
          failed && "text-destructive",
          warn && !failed && "text-warn",
          pulse && "animate-pulse",
        )}
      >
        {verb}
      </span>
      {(target || scope || !inlineSuffix) && (
        <span
          className={cn(
            "flex min-w-0 items-baseline gap-2 overflow-hidden",
            !inlineSuffix && "flex-1",
          )}
        >
          {target &&
            (separateTargetButton ? (
              <button
                type="button"
                className="relative max-w-full shrink-0 cursor-pointer truncate text-left hover:text-foreground"
                title={targetTitle ?? target}
                onClick={onTargetClick}
              >
                {targetLabel}
              </button>
            ) : (
              <span
                className={cn(
                  "max-w-full shrink-0 truncate",
                  !interactive && onTargetClick && "group-hover/row:text-foreground",
                )}
                title={targetTitle ?? target}
              >
                {targetLabel}
              </span>
            ))}
          {/* 主体优先完整展示，剩余空间交给次级说明截断；仅主体自身超宽时才截断主体。 */}
          {scope && (
            <span className="min-w-0 truncate text-xs text-text-tertiary/70" title={scope}>
              {scope}
            </span>
          )}
        </span>
      )}
      {!inlineSuffix && action && <span className="relative shrink-0">{action}</span>}
      <span className="flex shrink-0 items-center gap-1.5">
        {suffix}
        {indicator && <span className="relative flex shrink-0 items-center">{indicator}</span>}
        {interactive && (
          <ChevronRightIcon
            aria-hidden="true"
            className={cn(
              // 旋转会让图标盖在整行按钮上，点击应穿透到按钮。
              "pointer-events-none size-3.5 text-text-tertiary opacity-0 transition-all group-hover/row:opacity-100",
              open && "rotate-90",
            )}
          />
        )}
      </span>
      {inlineSuffix && action && <span className="relative shrink-0">{action}</span>}
    </div>
  );
}

// ---------- 思考 ----------

/** 简略档流式思考仅展示末尾 4 行；超过阈值后只解析有界尾段，避免长思维链每帧 O(L²) 重解析 Markdown。 */
const THINKING_TAIL_MAX_CHARS = 1200;
const THINKING_TAIL_KEEP_CHARS = 900;

/**
 * 截取流式思考末尾有界片段并补齐被截断的顶层代码围栏，保证视觉只露出最后几行时
 * Markdown 解析开销严格 O(1) 且不破坏语法结构。
 */
export function tailThinkingMarkdown(text: string): string {
  if (text.length <= THINKING_TAIL_MAX_CHARS) return text;
  const approxStart = Math.max(0, text.length - THINKING_TAIL_KEEP_CHARS);
  // 优先对齐到段落空行，其次对齐到换行边界，避免从行内语法中间截断。
  let start = approxStart;
  const para = text.indexOf("\n\n", approxStart);
  if (para >= 0 && para - approxStart <= 280 && text.length - (para + 2) >= 240) {
    start = para + 2;
  } else {
    const nl = text.indexOf("\n", approxStart);
    if (nl >= 0 && nl - approxStart <= 200 && text.length - (nl + 1) >= 240) {
      start = nl + 1;
    }
  }
  if (start <= 0) return text;

  // 检查被丢弃前缀中的代码围栏奇偶性：若截断点落在未闭合代码围栏内，在开头补一行起始围栏。
  let openFence: string | null = null;
  let openFenceLen = 0;
  let lineStart = 0;
  while (lineStart < start) {
    const lineEnd = text.indexOf("\n", lineStart);
    const end = lineEnd < 0 || lineEnd > start ? start : lineEnd;
    const line = text.slice(lineStart, end);
    const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line);
    if (match) {
      const marker = match[1];
      if (!openFence) {
        if (!(marker[0] === "`" && match[2].includes("`"))) {
          openFence = line.trimStart();
          openFenceLen = marker.length;
        }
      } else if (
        marker[0] === openFence[0] &&
        marker.length >= openFenceLen &&
        match[2].trim() === ""
      ) {
        openFence = null;
        openFenceLen = 0;
      }
    }
    if (lineEnd < 0) break;
    lineStart = lineEnd + 1;
  }

  const tail = text.slice(start);
  return openFence ? `${openFence}\n${tail}` : tail;
}

/**
 * 简略档流式中的思考：按有界尾段渲染 Markdown，
 * 视口只留末尾 {@link BRIEF_THINKING_ROWS} 行并贴底；内容溢出时顶部渐隐。
 */
function ThinkingTail({ text }: { text: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [clipped, setClipped] = useState(false);
  const displayText = useMemo(() => tailThinkingMarkdown(text), [text]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 流式正文每次增长都要重新贴底
  useLayoutEffect(() => {
    const node = ref.current;
    if (!node) return;
    const maxTop = Math.max(0, node.scrollHeight - node.clientHeight);
    if (maxTop > 0 && Math.abs(node.scrollTop - maxTop) > 1) {
      node.scrollTop = maxTop;
    }
    const nextClipped = maxTop > 1;
    setClipped((prev) => (prev === nextClipped ? prev : nextClipped));
  }, [displayText]);
  return (
    <div
      ref={ref}
      className={cn(
        "overflow-hidden",
        clipped && "[mask-image:linear-gradient(to_bottom,transparent,black_1.75rem)]",
      )}
      style={{ maxHeight: `calc(${BRIEF_THINKING_ROWS} * 1.5 * var(--font-size-prose-sm))` }}
    >
      <ThinkingProse text={displayText} animating />
    </div>
  );
}

function ThinkingProse({ text, animating }: { text: string; animating?: boolean }) {
  return (
    <div className="[--moc-prose-color:var(--muted-foreground)] [--moc-prose-leading:1.5] [--moc-prose-size:var(--font-size-prose-sm)]">
      <MessageResponse isAnimating={animating}>{text}</MessageResponse>
    </div>
  );
}

/** 历史子调用与之后追加的实时子调用互不重叠。 */
export const childCount = (tool: ToolBlock) =>
  tool.children.length + (tool.historyChildren?.count ?? 0);
const activityKey = (item: ActivityItem) => (item.kind === "group" ? item.id : item.block.id);
const activityEstimate = (item: ActivityItem) =>
  item.kind === "block" && item.block.kind === "tool" ? toolRowEstimate(item.block) : 28;

function ReasoningRow({
  block,
  axis,
  live,
  sessionId,
}: {
  block: Extract<Block, { kind: "reasoning" }>;
  axis: DetailLevel;
  live: boolean;
  sessionId: string;
}) {
  const t = useT();
  const [level, setLevel] = useThreadRowState(`thinking:${block.id}`, axis);
  const streaming = live && isStreamingReasoning(block);
  const now = useNow(streaming);
  const hasText = block.text.trim().length > 0;
  const elapsedMs = streaming ? Math.max(0, now - block.startedAt) : undefined;
  const verb = streaming
    ? t("verb.thinking_ing")
    : block.durationMs !== undefined
      ? t("act.thought_for", { n: formatDuration(block.durationMs) })
      : t("verb.thinking");
  const tokensText =
    !streaming && block.tokens && block.tokens > 0
      ? t(block.tokens === 1 ? "act.tokens_one" : "act.tokens_many", {
          n: block.tokens.toLocaleString(),
        })
      : undefined;
  // 完整档展开全文；简略档只在流式中露出末尾，结束后收成标题行；隐藏档只有标题。
  const body = !hasText ? null : level === "full" ? (
    block.history ? (
      <FullHistoryText
        sessionId={sessionId}
        source={block.history}
        render={(text) => <ThinkingProse text={text} animating={false} />}
      />
    ) : (
      <ThinkingProse text={block.text} animating={streaming} />
    )
  ) : level === "brief" && streaming ? (
    <ThinkingTail text={block.text} />
  ) : null;
  // 流式手动收起隐藏实时尾行只留标题；思考结束后，非隐藏全局档位的折叠态恢复单行摘要预览。
  const showSnippet = !body && !streaming && axis !== "hidden";
  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={verb}
        target={showSnippet ? activitySnippet(block, 160) : undefined}
        pulse={streaming}
        interactive={hasText}
        open={level === "full"}
        sticky={hasText}
        inlineSuffix
        onToggle={() => setLevel(level === "full" ? "hidden" : "full")}
        suffix={
          streaming ? (
            <Duration ms={elapsedMs} />
          ) : tokensText ? (
            <span className="text-2xs tabular-nums text-text-tertiary">· {tokensText}</span>
          ) : undefined
        }
      />
      <FoldPanel
        open={Boolean(body)}
        className="ml-0.5 border-l border-border-subtle pt-0.5 pb-2 pl-3"
      >
        {body}
      </FoldPanel>
    </div>
  );
}

// ---------- 工具 ----------

type DiffTotal = { added: number; removed: number };

function addFileStats(files: HistoryFileStat[], total: DiffTotal) {
  for (const file of files) {
    if (isSessionArtifactPath(file.path)) continue;
    total.added += file.added;
    total.removed += file.removed;
  }
}

/** 把工具块自身真实工作区文件 diff（不含实时子调用与会话私有工件）及历史子调用统计的行数累加进 total。 */
function addDiffTotals(tools: readonly ToolBlock[], total: DiffTotal): DiffTotal {
  for (const tool of tools) {
    for (const change of tool.historyChildren?.changes ?? []) {
      addFileStats(change.files, total);
    }
    for (const file of tool.diff?.files ?? []) {
      if (isSessionArtifactPath(file.path)) continue;
      const stats = diffStats(file);
      total.added += stats.added;
      total.removed += stats.removed;
    }
  }
  return total;
}

// 按不可变 ToolBlock 引用缓存递归 diff 统计，流式更新时已完成工具 O(1) 命中。
const toolDiffTotalCache = new WeakMap<ToolBlock, DiffTotal>();

function cachedToolDiffTotal(tool: ToolBlock): DiffTotal {
  const cached = toolDiffTotalCache.get(tool);
  if (cached) return cached;
  const total: DiffTotal = { added: 0, removed: 0 };
  addDiffTotals([tool], total);
  for (const child of tool.children) {
    const sub = cachedToolDiffTotal(child);
    total.added += sub.added;
    total.removed += sub.removed;
  }
  toolDiffTotalCache.set(tool, total);
  return total;
}

/** 本轮全部工具（含子调用）的改动行数合计：过程标题的 +N −M。 */
export function turnDiffTotal(blocks: readonly Block[]): DiffTotal {
  const total = { added: 0, removed: 0 };
  for (const block of blocks) {
    if (block.kind === "tool") {
      const sub = cachedToolDiffTotal(block);
      total.added += sub.added;
      total.removed += sub.removed;
    } else if (block.kind === "history-work") {
      for (const change of block.work.changes ?? []) addFileStats(change.files, total);
    }
  }
  return total;
}

/** 内置工具导流小提示：透明转发执行用品牌淡底，写/改拦截未执行用警告淡底；悬停展示面向人类的说明。 */
function PreferBuiltinBadge({ hint }: { hint: PreferBuiltinHint }) {
  const hasProvider = useHasTooltipProvider();
  const isBlocked = hint.mode === "blocked";
  const badge = (
    <Badge
      variant="brand"
      data-forward-hint=""
      data-forward-mode={hint.mode}
      aria-label={hint.tooltip}
      title={hasProvider ? undefined : hint.tooltip}
      className={cn(
        "relative cursor-default gap-1 px-1.5 py-px font-medium transition-colors",
        isBlocked
          ? "bg-warn/10 text-warn hover:bg-warn/15"
          : "bg-brand/10 text-brand hover:bg-brand/15",
      )}
    >
      <ForwardIcon className="size-3 shrink-0" aria-hidden="true" />
      <span>{hint.label}</span>
    </Badge>
  );
  if (!hasProvider) return badge;
  return (
    <Tooltip>
      <TooltipTrigger asChild>{badge}</TooltipTrigger>
      <TooltipContent side="top">{hint.tooltip}</TooltipContent>
    </Tooltip>
  );
}

const MAX_WARNING_TARGETS = 3;

function formatWarningAria(item: ToolWarningItem): string {
  const head = item.label ? `${item.label}: ${item.summary}` : item.summary;
  return item.targets?.length ? `${head} (${item.targets.join(", ")})` : head;
}

function WarningEntry({ item }: { item: ToolWarningItem }) {
  const targets = item.targets ?? [];
  const shown = targets.slice(0, MAX_WARNING_TARGETS);
  const hidden = targets.slice(MAX_WARNING_TARGETS);
  return (
    <div className="space-y-1">
      {item.label && (
        <div className="truncate font-mono text-2xs font-medium text-foreground">{item.label}</div>
      )}
      <div className="leading-5 text-muted-foreground [overflow-wrap:anywhere]">{item.summary}</div>
      {shown.length > 0 && (
        <div className="flex flex-wrap items-center gap-1 pt-0.5">
          {shown.map((target) => (
            <code
              key={target}
              title={target}
              className="max-w-full truncate rounded-xs bg-accent px-1.5 py-px font-mono text-2xs text-foreground"
            >
              {target}
            </code>
          ))}
          {hidden.length > 0 && (
            <span className="text-2xs tabular-nums text-text-tertiary" title={hidden.join(", ")}>
              +{hidden.length}
            </span>
          )}
        </div>
      )}
    </div>
  );
}

/**
 * 紧跟工具尾注的静默提示徽章（警告 / 失败）：常态只留图标与计数，
 * 悬停、聚焦或轻点时在浮层展示 children。
 */
function HintBadge({
  tone,
  icon: Icon,
  ariaLabel,
  count = 1,
  children,
}: {
  tone: "warn" | "error";
  icon: LucideIcon;
  ariaLabel: string;
  /** 多条汇总时的计数；单条不显示。 */
  count?: number;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  return (
    <HoverCard open={open} onOpenChange={setOpen} openDelay={200} closeDelay={120}>
      <HoverCardTrigger asChild>
        <button
          type="button"
          data-hint-badge={tone}
          aria-label={ariaLabel}
          aria-expanded={open}
          onClick={(event) => {
            event.stopPropagation();
            setOpen((current) => !current);
          }}
          className={cn(
            "inline-flex h-5 shrink-0 cursor-pointer items-center gap-1 rounded-sm px-1 text-2xs leading-none transition-colors",
            tone === "error"
              ? "text-destructive/85 hover:bg-destructive/10 hover:text-destructive data-[state=open]:bg-destructive/10 data-[state=open]:text-destructive"
              : "text-warn/85 hover:bg-warn/10 hover:text-warn data-[state=open]:bg-warn/10 data-[state=open]:text-warn",
          )}
        >
          <Icon className="size-3 shrink-0" aria-hidden="true" />
          {count > 1 && <span className="font-medium tabular-nums">{count}</span>}
        </button>
      </HoverCardTrigger>
      <HoverCardContent
        align="start"
        side="top"
        sideOffset={6}
        collisionPadding={12}
        className="w-auto min-w-44 max-w-80 rounded-[10px] bg-popover/95 p-0 text-xs text-muted-foreground backdrop-blur-md shadow-[var(--elevation-popover)]"
      >
        {children}
      </HoverCardContent>
    </HoverCard>
  );
}

/** 警告徽标；浮层展示面向人类的聚合摘要。 */
function ToolWarnBadge({ items }: { items: readonly ToolWarningItem[] }) {
  const t = useT();
  if (items.length === 0) return null;
  return (
    <HintBadge
      tone="warn"
      icon={AlertTriangleIcon}
      ariaLabel={items.map(formatWarningAria).join("; ")}
      count={items.length}
    >
      {items.length === 1 ? (
        <div className="px-3 py-2">
          <WarningEntry item={items[0]} />
        </div>
      ) : (
        <div>
          <div className="flex items-center gap-1.5 border-b border-border-subtle px-3 py-1.5 text-2xs font-medium text-muted-foreground">
            <AlertTriangleIcon className="size-3 shrink-0 text-warn" aria-hidden="true" />
            <span className="tabular-nums">{t("tw.header_many", { n: items.length })}</span>
          </div>
          <ul className="divide-y divide-border-subtle">
            {items.map((item, index) => (
              <li
                // biome-ignore lint/suspicious/noArrayIndexKey: 警告摘要为只读快照，顺序稳定
                key={`${item.label ?? ""}:${index}`}
                className="px-3 py-2"
              >
                <WarningEntry item={item} />
              </li>
            ))}
          </ul>
        </div>
      )}
    </HintBadge>
  );
}

/** 失败徽标；浮层直接展示原始错误内容，不摘要、不改写。 */
function ToolErrorBadge({
  text,
  tool,
  sessionId,
}: {
  text: string;
  tool: ToolBlock;
  sessionId: string;
}) {
  const render = (body: string) => (
    <pre className="max-h-80 overflow-auto px-3 py-2 font-mono whitespace-pre-wrap [overflow-wrap:anywhere]">
      {body}
    </pre>
  );
  return (
    <HintBadge tone="error" icon={CircleAlertIcon} ariaLabel={text.split("\n", 1)[0] ?? ""}>
      {hasDeferredTool(tool) ? (
        <FullHistoryTool
          tool={tool}
          sessionId={sessionId}
          render={(full) => render(toolFailureText(full) ?? text)}
        />
      ) : (
        render(text)
      )}
    </HintBadge>
  );
}

function toolSuffix(
  tool: ToolBlock,
  stat?: string,
  statError?: boolean,
  statWarn?: boolean,
  now = Date.now(),
  forwardHint?: PreferBuiltinHint | null,
): ReactNode {
  if (tool.preview) {
    return (
      <span className="text-2xs text-text-tertiary">
        {tool.status === "queued" ? t("act.queued") : t("act.generating")}
      </span>
    );
  }
  if (tool.job && !forwardHint) {
    const job = tool.job;
    const isBackground = job.origin !== "foreground";
    if (jobActive(job)) {
      const elapsed = Math.max(0, now - job.started_at_ms);
      return (
        <>
          {tool.awaitingPermission ? (
            <span className="text-2xs text-warn">{t("act.wait_auth")}</span>
          ) : job.status === "killing" ? (
            <>
              <Loader2Icon className="size-3 animate-spin text-text-tertiary" />
              <span className="text-2xs text-text-tertiary">{jobStatusLabel(job)}</span>
            </>
          ) : job.stalled ? (
            <span className="text-2xs text-warn">{jobStatusLabel(job)}</span>
          ) : (
            <>
              <Loader2Icon
                className={cn(
                  "size-3 animate-spin",
                  isBackground ? "text-brand" : "text-text-tertiary",
                )}
              />
              {isBackground && (
                <span className="text-2xs text-text-tertiary">{jobStatusLabel(job)}</span>
              )}
            </>
          )}
          <Duration ms={elapsed} />
        </>
      );
    }
    // 前台正常完成不额外贴 `finished`，与历史回放及普通工具保持一致。
    if (
      isBackground ||
      job.status !== "exited" ||
      job.exit_code !== 0 ||
      jobUnexpectedPersistentExit(job)
    ) {
      const statusClass = toolFailed(tool) ? "text-destructive" : jobStatusClass(job);
      return (
        <>
          <span className={cn("text-2xs", statusClass)}>{jobStatusLabel(job)}</span>
          <Duration ms={job.duration_ms ?? tool.durationMs} />
        </>
      );
    }
  }
  if (tool.status === "running") {
    return (
      <>
        {tool.awaitingPermission ? (
          <span className="text-2xs text-warn">{t("act.wait_auth")}</span>
        ) : (
          <Loader2Icon className="size-3 animate-spin text-text-tertiary" />
        )}
      </>
    );
  }
  if (tool.status === "denied")
    return <span className="text-2xs text-warn">{t("act.denied")}</span>;
  if (tool.status === "cancelled") {
    return (
      <>
        <span className="text-2xs text-text-tertiary">{t("act.cancelled")}</span>
        <Duration ms={tool.durationMs} />
      </>
    );
  }
  const total = addDiffTotals([tool], { added: 0, removed: 0 });
  return (
    <>
      {forwardHint && <PreferBuiltinBadge hint={forwardHint} />}
      {stat && (
        <span
          className={cn(
            "text-2xs tabular-nums",
            statError ? "text-destructive" : statWarn ? "text-warn" : "text-text-tertiary",
          )}
        >
          {stat}
        </span>
      )}
      {(total.added > 0 || total.removed > 0) && <DiffStat {...total} />}
      {tool.diff?.truncated && <span className="text-2xs text-text-tertiary">…</span>}
      <Duration ms={tool.durationMs} />
    </>
  );
}

function ToolArtifactIcon({ kind, uri }: { kind: VisualArtifactKind; uri: string }) {
  const cls = "size-3.5 shrink-0";
  if (kind === "widget") return <CodeXmlIcon className={cls} aria-hidden="true" />;
  if (kind === "sketch") return <PencilIcon className={cls} aria-hidden="true" />;
  switch (classifyArtifact(basenameOfUri(uri))) {
    case "image":
      return <ImageIcon className={cls} aria-hidden="true" />;
    case "data":
      return <DatabaseIcon className={cls} aria-hidden="true" />;
    case "code":
      return <FileCode2Icon className={cls} aria-hidden="true" />;
    default:
      return <FileTextIcon className={cls} aria-hidden="true" />;
  }
}

function ReaskAction({ sessionId, toolCallId }: { sessionId: string; toolCallId: string }) {
  const t = useT();
  const readOnly = useTranscript((state) => state.bySession[sessionId]?.readOnly === true);
  const [reasking, setReasking] = useState(false);
  if (readOnly) return null;

  return (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      disabled={reasking}
      className="h-auto rounded px-1 text-2xs text-brand hover:bg-brand/10 hover:text-brand"
      onClick={(event) => {
        event.stopPropagation();
        if (reasking) return;
        setReasking(true);
        void reanswerAsk(sessionId, toolCallId).finally(() => setReasking(false));
      }}
    >
      {t("act.reask")}
    </Button>
  );
}

type ToolRowProps = {
  tool: ToolBlock;
  axis: DetailLevel;
  sessionId: string;
  /** 仅顶层行钉住标题；嵌套子工具与合并组成员由各自的组头承载折叠入口。 */
  sticky?: boolean;
};

/** 面向用户的会话工件按需挂载自然语言标题订阅；普通工作区工具绕过本层，零额外 store 订阅。 */
function ArtifactToolRow(props: ToolRowProps & { artifactUri: string }) {
  const { tool, sessionId, artifactUri } = props;
  const artifactKind = artifactKindOf(artifactUri);
  const artifactResourceTitle = useFiles(
    (state) => state.bySession[sessionId]?.resourceTitles?.[artifactUri],
  );
  const artifactTabContent = useFiles((state) => {
    const key = targetKey({ kind: "resource", uri: artifactUri });
    return state.bySession[sessionId]?.tabs.find((tab) => targetKey(tab.target) === key)?.content;
  });
  const artifactWidgetContent = useWidgetArtifacts((state) =>
    artifactKind === "widget"
      ? state.entries[widgetArtifactKey(sessionId, artifactUri)]?.content
      : undefined,
  );
  const artifactSketchContent = useSketchArtifacts((state) =>
    artifactKind === "sketch"
      ? state.entries[sketchArtifactKey(sessionId, artifactUri)]?.content
      : undefined,
  );
  const artifactFenceTitle = useTranscript((state) =>
    artifactKind === "widget" || artifactKind === "sketch"
      ? state.artifactTitles[sessionId]?.[artifactUri]?.widgetFenceTitle
      : undefined,
  );
  const artifactLinkLabel = useTranscript((state) =>
    artifactKind && artifactKind !== "plan"
      ? state.artifactTitles[sessionId]?.[artifactUri]?.linkLabel
      : undefined,
  );
  const artifactPriorWriteTitle = useTranscript((state) =>
    tool.name === "write" ? undefined : state.artifactTitles[sessionId]?.[artifactUri]?.writeTitle,
  );
  const artifactInfo = resolveToolArtifact(tool, {
    resourceTitle: artifactResourceTitle,
    content: artifactWidgetContent ?? artifactSketchContent ?? artifactTabContent,
    fenceTitle: artifactFenceTitle,
    linkLabel: artifactLinkLabel,
    priorWriteTitle: artifactPriorWriteTitle,
  });
  return <ToolRowCore {...props} artifactUri={artifactUri} artifactInfo={artifactInfo} />;
}

const ToolRow = memo(function ToolRow(props: ToolRowProps) {
  const artifactUri = toolArtifactUri(props.tool);
  if (artifactUri) return <ArtifactToolRow {...props} artifactUri={artifactUri} />;
  return <ToolRowCore {...props} artifactUri={null} artifactInfo={null} />;
});

function ToolRowCore({
  tool,
  axis,
  sessionId,
  sticky,
  artifactUri,
  artifactInfo,
}: ToolRowProps & {
  artifactUri: string | null;
  artifactInfo: ReturnType<typeof resolveToolArtifact>;
}) {
  const t = useT();
  const inheritedNotices = useAncestorNotices();
  const [level, setLevel] = useThreadRowState(`tools:row:${tool.id}`, axis);
  const childrenReadyRef = useRef(false);
  const childRows = useMemo(() => groupChildReads(tool.children), [tool.children]);
  useEffect(() => {
    childrenReadyRef.current = true;
  }, []);
  const now = useNow(Boolean(tool.job && jobActive(tool.job)));
  const args = useMemo(() => parseArgs(tool.arguments), [tool.arguments]);
  const headline = useMemo(() => toolHeadline(tool), [tool]);

  const target =
    tool.job && tool.job.origin !== "foreground" ? jobLabel(tool.job) : headline.target;
  const forwardHint = preferBuiltinHint(tool);
  const blockedRedirect = forwardHint?.mode === "blocked";
  const failed = toolFailed(tool) && !blockedRedirect;
  const failureText = failed ? toolFailureText(tool) : undefined;
  const warnings = toolWarnings(tool, inheritedNotices);
  const interactive =
    ((hasDeferredTool(tool) && !artifactUri) || toolExpandable(tool)) &&
    Boolean(
      tool.preview ||
        tool.result ||
        tool.liveOutput ||
        tool.diff ||
        tool.arguments.trim() ||
        tool.progress?.length,
    );
  const toggle = () => setLevel(toggledLevel(axis, level));
  const openAgent = (agentId: string) => {
    navigateToSubagent(sessionId, agentId);
  };
  const body =
    level === "full" && hasDeferredTool(tool) ? (
      <FullHistoryTool
        sessionId={sessionId}
        tool={tool}
        render={(full) => (
          <>
            {toolBody(full, level, () => {}, openAgent, sessionId)}
            {full.images !== tool.images && full.images.length > 0 && full.name !== "image_gen" && (
              <ToolExtras tool={full} sessionId={sessionId} showProgress={false} />
            )}
          </>
        )}
      />
    ) : (
      toolBody(tool, level, () => setLevel("full"), openAgent, sessionId)
    );
  // 单目标子代理工具：点击标题直接进入 Full View，不再追加行尾 Open 按钮。
  const targetAgentId = (() => {
    if (tool.preview) return null;
    if (tool.name === "spawn_agent") {
      const spawned = parseSpawnedAgents(tool.result);
      return spawned.length === 1 ? spawned[0].agentId : null;
    }
    if (tool.name === "stop_agent") {
      return typeof args.agent_id === "string" && args.agent_id ? args.agent_id : null;
    }
    if (tool.name === "message_agent") {
      const receipts = parseMessageReceipts(tool.result);
      return receipts && receipts.length === 1 && receipts[0].agent_id
        ? receipts[0].agent_id
        : null;
    }
    return null;
  })();
  const boardEntry =
    tool.name === "swarm" &&
    !failed &&
    !tool.preview &&
    (args.action === "status" || args.action === "add");
  // 会话可视化工件点击直达侧栏预览；Skill 点击打开 SKILL.md；普通 read/edit/write 打开文件分页。
  const targetClick = (() => {
    if (targetAgentId) return () => openAgent(targetAgentId);
    if (boardEntry)
      return () =>
        usePanel
          .getState()
          .openTab(rootSessionOf(sessionId), { kind: "swarm" }, { preview: false });
    if (tool.preview) return undefined;
    if (artifactInfo) {
      return () => openFile(sessionId, { kind: "resource", uri: artifactInfo.uri }, { pin: true });
    }
    if (tool.name === "skill" && !failed && headline.target) {
      return () =>
        openFile(
          sessionId,
          { kind: "resource", uri: `skill://${headline.target}/SKILL.md` },
          { pin: true },
        );
    }
    if (tool.name !== "read" && tool.name !== "edit" && tool.name !== "write") return undefined;
    const rawTarget = headline.target;
    if (!rawTarget) return undefined;
    return () => {
      const cwd = useTranscript.getState().bySession[sessionId]?.info.cwd ?? "";
      const parsed = parseLinkTarget(rawTarget, cwd);
      const offset = tool.name === "read" ? argOffset(tool) : undefined;
      if (parsed) openFile(sessionId, parsed.target, { line: parsed.line ?? offset });
    };
  })();
  // wait_agent / sidekick 的进度行已由 toolBody 渲染，避免在 ToolExtras 中重复展示。
  const showExtraProgress =
    tool.name !== "wait_agent" && tool.name !== "sidekick" && Boolean(tool.progress?.length);
  // image_gen（以及包含已完成 image_gen 子调用的 execute）已由 ImageGenCard 展示高清图，避免重复缩略图。
  const suppressToolImages =
    (!failed && tool.name === "image_gen") ||
    (tool.name === "execute" &&
      tool.children.some((child) => child.name === "image_gen" && !toolFailed(child)));
  const extras =
    level !== "hidden" &&
    (level === "full" || bodyPolicy(tool.name) !== "summary" || tool.name === "web_fetch") &&
    ((!suppressToolImages && tool.images.length > 0) || showExtraProgress);
  const canBackground = tool.job?.origin === "foreground" && tool.job.status === "running";
  const background = () => {
    if (!tool.job) return;
    void rpc
      .call<JobResult>("job/background", { session_id: sessionId, job_id: tool.job.job_id })
      .catch((error) =>
        toast.error(
          t("act.bg_failed", {
            error: error instanceof Error ? error.message : String(error),
          }),
        ),
      );
  };
  // 已收场的提问可以重答：core 截回未回答状态后按原参数重放提问卡片。
  const canReask = tool.name === "ask" && !tool.preview && tool.status !== "running";
  const headerAction = canBackground ? (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      className="h-auto rounded px-1 text-2xs text-brand hover:bg-brand/10 hover:text-brand"
      onClick={(event) => {
        event.stopPropagation();
        background();
      }}
    >
      {t("act.to_bg")}
    </Button>
  ) : canReask ? (
    <ReaskAction sessionId={sessionId} toolCallId={tool.toolCallId} />
  ) : undefined;
  const isFileTool = tool.name === "read" || tool.name === "edit" || tool.name === "write";
  const isToolActive =
    Boolean(tool.preview) ||
    tool.status === "running" ||
    tool.status === "generating" ||
    tool.status === "queued";
  const verb = artifactInfo
    ? artifactInfo.action === "create"
      ? isToolActive
        ? "Creating"
        : "Created"
      : artifactInfo.action === "update"
        ? isToolActive
          ? "Updating"
          : "Updated"
        : "Read"
    : (headline.verb ?? toolDisplayName(tool.name, args));
  const displayTarget = boardEntry
    ? t("sw.open")
    : artifactInfo
      ? artifactInfo.title
      : isFileTool && headline.target
        ? headline.target
            .replace(/[\\/]+$/, "")
            .split(/[\\/]/)
            .pop() || headline.target
        : target;
  return (
    <div>
      <RowHeader
        atMs={sticky ? tool.atMs : undefined}
        verb={verb}
        // 会话可视化工件展示自然语言标题与轻量类型图标，隐藏内部 .html/.json 路径；普通文件工具只留文件名。
        target={displayTarget}
        targetIcon={
          artifactInfo ? (
            <ToolArtifactIcon kind={artifactInfo.kind} uri={artifactInfo.uri} />
          ) : undefined
        }
        targetTitle={
          artifactInfo
            ? artifactInfo.title
            : isFileTool && headline.target
              ? headline.target
              : undefined
        }
        scope={headline.scope}
        failed={failed}
        warn={blockedRedirect}
        pulse={tool.status === "generating"}
        suffix={toolSuffix(
          tool,
          artifactInfo ? undefined : headline.stat,
          headline.statError,
          headline.statWarn,
          now,
          forwardHint,
        )}
        inlineSuffix
        action={headerAction}
        indicator={
          failureText || warnings.length > 0 ? (
            <>
              {failureText && (
                <ToolErrorBadge text={failureText} tool={tool} sessionId={sessionId} />
              )}
              {warnings.length > 0 ? <ToolWarnBadge items={warnings} /> : null}
            </>
          ) : undefined
        }
        interactive={interactive}
        open={level === "full"}
        sticky={sticky && interactive}
        onToggle={toggle}
        onTargetClick={targetClick}
      />
      <FoldPanel open={Boolean(body || extras)} className="space-y-1.5 pt-0.5 pb-2">
        {body}
        {extras && (
          <ToolExtras
            tool={tool}
            sessionId={sessionId}
            showProgress={showExtraProgress}
            showImages={!suppressToolImages}
          />
        )}
      </FoldPanel>
      {/* 执行中重新 attach 时，快照前完成的子调用只有历史计数，之后的子调用由实时事件追加；两者按先后共用一棵树。 */}
      {(tool.historyChildren || tool.children.length > 0) && (
        <NoticeScope result={tool.result}>
          <TreeBranchList>
            {tool.historyChildren && (
              <HistoryChildRows
                parent={tool}
                axis={axis}
                sessionId={sessionId}
                closesBranch={tool.children.length === 0}
              />
            )}
            {tool.children.length > 0 && (
              <ThreadWindow
                scope={`child:${tool.id}`}
                items={childRows}
                rowKey={keyedActivity}
                estimate={childEstimate}
                render={(child, index) => (
                  <StreamRow
                    animate={
                      childRows.length <= FOLD_HEIGHT_LIMIT &&
                      (tool.status === "running" || tool.status === "generating") &&
                      childrenReadyRef.current
                    }
                  >
                    <TreeBranchItem isLast={index === childRows.length - 1}>
                      <ChildToolRow key={axis} row={child} axis={axis} sessionId={sessionId} />
                    </TreeBranchItem>
                  </StreamRow>
                )}
              />
            )}
          </TreeBranchList>
        </NoticeScope>
      )}
    </div>
  );
}

/** read 的 offset 起始行（入参 JSON 里的数字）。 */
function argOffset(tool: ToolBlock): number | undefined {
  try {
    const offset = (JSON.parse(tool.arguments) as { offset?: number }).offset;
    return typeof offset === "number" && offset > 0 ? offset : undefined;
  } catch {
    return undefined;
  }
}

/** 子代理进度行与工具返回的图片。 */
function ToolExtras({
  tool,
  sessionId,
  showProgress,
  showImages = true,
}: {
  tool: ToolBlock;
  sessionId: string;
  showProgress: boolean;
  showImages?: boolean;
}) {
  const t = useT();
  return (
    <>
      {showProgress && tool.progress && tool.progress.length > 0 && (
        <div className="space-y-1 rounded-lg bg-code px-3 py-2 text-xs">
          {tool.progress.map((row) => (
            <div key={row.agent_id} className="flex items-center gap-2">
              {row.status === "running" || row.status === "queued" ? (
                <Loader2Icon className="size-3 animate-spin text-brand" />
              ) : (
                <span
                  className={cn(
                    "size-1.5 rounded-full",
                    row.status === "failed" ? "bg-destructive" : "bg-success",
                  )}
                />
              )}
              <button
                type="button"
                onClick={() => navigateToSubagent(sessionId, row.agent_id)}
                className="min-w-0 flex-1 truncate text-left transition-colors hover:text-foreground"
              >
                {row.title}
              </button>
              {row.activity && <span className="truncate text-text-tertiary">{row.activity}</span>}
              <span className="font-mono text-2xs text-text-tertiary">
                {formatDuration(row.elapsed_ms)}
              </span>
            </div>
          ))}
        </div>
      )}
      {showImages && tool.images.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {tool.images.map((image, index) => {
            const src = imageSrc(image);
            const origin = `tool:${tool.toolCallId}:${index}`;
            const name =
              (tool.name === "read" && toolHeadline(tool).target) ||
              `${tool.name} output image ${index + 1}`;
            return (
              <ImagePreview
                key={origin}
                src={src}
                alt={t("act.tool_image")}
                title={t("act.tool_image")}
                commentTarget={{ draftKey: sessionId, origin, name }}
              >
                {(preview) => (
                  <button
                    type="button"
                    onClick={preview}
                    className="block cursor-zoom-in overflow-hidden rounded-lg bg-code transition-opacity hover:opacity-90"
                  >
                    <img
                      src={src}
                      alt={t("act.tool_image")}
                      className="max-h-48 max-w-[240px] object-contain"
                    />
                  </button>
                )}
              </ImagePreview>
            );
          })}
        </div>
      )}
    </>
  );
}

/** 树形分支连接线容器（用于批量工具展开子项与 execute 等嵌套子工具）。 */
function TreeBranchList({ children }: { children: ReactNode }) {
  return (
    <div className="ml-1" data-tree-list="">
      {children}
    </div>
  );
}

/** 单条树形子项：非末项贯穿竖线（├─），末项竖线止于标题行垂直中点（└─）。 */
function TreeBranchItem({ isLast, children }: { isLast: boolean; children: ReactNode }) {
  return (
    <div className="relative pl-3.5" data-tree-branch={isLast ? "last" : "middle"}>
      <span
        aria-hidden="true"
        className={cn(
          "pointer-events-none absolute top-0 left-0 w-px bg-border-strong",
          isLast ? "h-[0.8125rem]" : "bottom-0",
        )}
      />
      <span
        aria-hidden="true"
        className="pointer-events-none absolute top-[0.8125rem] left-0 h-px w-2.5 bg-border-strong"
      />
      {children}
    </div>
  );
}

const childEstimate = (row: ChildRow) =>
  row.kind === "chunks" || row.kind === "reads" ? 28 : toolRowEstimate(row);

function ChildToolRow({
  row,
  axis,
  sessionId,
}: {
  row: ChildRow;
  axis: DetailLevel;
  sessionId: string;
}) {
  return row.kind === "chunks" || row.kind === "reads" ? (
    <ToolGroupRow
      name="read"
      tools={row.tools}
      progress={row.summary}
      axis={axis}
      sessionId={sessionId}
    />
  ) : (
    <ToolRow tool={row} axis={axis} sessionId={sessionId} />
  );
}

const childIndexKey = (index: number) => String(index);

function HistoryChildRows({
  parent,
  axis,
  sessionId,
  closesBranch,
}: {
  parent: ToolBlock;
  axis: DetailLevel;
  sessionId: string;
  /** 后面没有实时子调用时，末行收束树线。 */
  closesBranch: boolean;
}) {
  const count = parent.historyChildren?.count ?? 0;
  const offsets = useMemo(
    () =>
      Array.from(
        { length: Math.ceil(count / HISTORY_CHILD_ROWS) },
        (_, index) => index * HISTORY_CHILD_ROWS,
      ),
    [count],
  );
  return (
    <ThreadWindow
      scope={`history-child:${parent.id}`}
      items={offsets}
      rowsPerItem={Math.min(count, HISTORY_CHILD_ROWS)}
      estimate={(offset) => 28 * Math.min(count - offset, HISTORY_CHILD_ROWS)}
      rowKey={childIndexKey}
      render={(offset) => (
        <HistoryChildPage
          parent={parent}
          offset={offset}
          axis={axis}
          sessionId={sessionId}
          closesBranch={closesBranch && offset + HISTORY_CHILD_ROWS >= count}
        />
      )}
    />
  );
}

function HistoryChildPage({
  parent,
  offset,
  closesBranch,
  axis,
  sessionId,
}: {
  parent: ToolBlock;
  offset: number;
  closesBranch: boolean;
  axis: DetailLevel;
  sessionId: string;
}) {
  const reader = useHistoryView(sessionId, {
    kind: "children",
    parent_tool_call_id: parent.toolCallId,
    offset,
  });
  const payload = reader.payload;
  const rows = useMemo(
    () =>
      payload?.kind === "children"
        ? groupChildReads(payload.items.map((preview) => historyChildBlock(parent, preview)))
        : undefined,
    [parent, payload],
  );
  if (!rows) return <HistoryReadStatus {...reader} />;
  return rows.map((row, index) => (
    <TreeBranchItem key={row.id} isLast={closesBranch && index === rows.length - 1}>
      <ChildToolRow key={axis} row={row} axis={axis} sessionId={sessionId} />
    </TreeBranchItem>
  ));
}

function ToolGroupRow({
  name,
  tools,
  progress,
  axis,
  sessionId,
}: {
  name: string;
  tools: ToolBlock[];
  progress?: GroupSummary;
  axis: DetailLevel;
  sessionId: string;
}) {
  const t = useT();
  const inheritedNotices = useAncestorNotices();
  const failedCount = tools.filter(toolFailed).length;
  const groupWarnings = toolGroupWarnings(tools, inheritedNotices);
  const [open, setOpen] = useThreadRowState(
    `tools:group:${tools[0].id}`,
    axis === "full" || failedCount > 0,
  );
  const allPreview = tools.every((tool) => Boolean(tool.preview));
  const running = tools.some((tool) => tool.status === "running" || Boolean(tool.preview));
  const summary = progress ?? toolGroupSummary(name, tools);
  const verb = toolDisplayName(name);
  return (
    <div>
      <RowHeader
        atMs={progress ? undefined : tools[0]?.atMs}
        verb={verb}
        target={summary.target}
        targetTitle={summary.targetTitle}
        failed={failedCount > 0}
        pulse={allPreview && tools.some((tool) => tool.status === "generating")}
        interactive
        open={open}
        sticky={!progress}
        inlineSuffix
        indicator={
          !open && groupWarnings.length > 0 ? <ToolWarnBadge items={groupWarnings} /> : undefined
        }
        onToggle={() => setOpen(!open)}
        suffix={
          allPreview ? (
            <span className="text-2xs text-text-tertiary">
              {tools.every((tool) => tool.status === "queued")
                ? t("act.queued")
                : t("act.generating")}
            </span>
          ) : running ? (
            <>
              {progress && (
                <span className="text-2xs tabular-nums text-text-tertiary">{progress.stat}</span>
              )}
              <Loader2Icon className="size-3 animate-spin text-text-tertiary" />
            </>
          ) : (
            <>
              {failedCount > 0 && (
                <span className="text-2xs text-destructive">
                  {t("grp.failed", { n: failedCount })}
                </span>
              )}
              {summary.stat && (
                <span className="text-2xs tabular-nums text-text-tertiary">{summary.stat}</span>
              )}
            </>
          )
        }
      />
      <FoldPanel open={open} longList={tools.length > FOLD_HEIGHT_LIMIT}>
        <TreeBranchList>
          <ThreadWindow
            scope={`tool-group:${tools[0].id}`}
            items={tools}
            rowKey={keyedActivity}
            estimate={toolRowEstimate}
            render={(tool, index) => (
              <TreeBranchItem isLast={index === tools.length - 1}>
                <ToolRow key={axis} tool={tool} axis={axis} sessionId={sessionId} />
              </TreeBranchItem>
            )}
          />
        </TreeBranchList>
      </FoldPanel>
    </div>
  );
}

// ---------- 其他块 ----------

/** `!cmd` 手动命令与 bash 工具同一套呈现。 */
function bashAsTool(block: Extract<Block, { kind: "bash" }>): ToolBlock {
  let status: ToolBlock["status"] = block.status ?? (block.isError ? "error" : "completed");
  if (block.job) status = jobRunState(block.job);
  else if (block.status === undefined && block.output === undefined) status = "running";
  return {
    kind: "tool",
    id: block.id,
    toolCallId: block.toolCallId ?? block.id,
    name: "bash",
    arguments: JSON.stringify({
      command: block.command,
      exclude_from_context: Boolean(block.excludeFromContext),
    }),
    status,
    result: block.output ?? block.liveOutput,
    isError: Boolean(block.isError),
    images: [],
    children: [],
    awaitingPermission: false,
    job: block.job,
    liveOutput: block.liveOutput,
    durationMs: block.durationMs,
    atMs: block.atMs,
    historyResult: block.history?.id,
  };
}

/** 后台异常只留摘要和日志入口；单条对齐 NoticeRow，多条对齐 WorkFold 发丝收纳。 */
export function JobNoticeGroup({
  blocks,
  sessionId,
}: {
  blocks: Extract<Block, { kind: "job-notice" }>[];
  sessionId: string;
}) {
  const t = useT();
  const [open, setOpen] = useThreadRowState<boolean>(`jobs:${blocks[0].id}`, false);
  const renderRow = ({ id, job }: Extract<Block, { kind: "job-notice" }>, standalone: boolean) => {
    const label = jobLabel(job);
    const failed = jobFailed(job);
    return (
      <div
        key={id}
        className={cn(
          "flex min-w-0 items-center gap-2 text-ui text-muted-foreground",
          standalone ? "min-h-7" : "min-h-6.5",
        )}
      >
        {standalone &&
          (failed ? (
            <CircleXIcon className="size-3.5 shrink-0 text-destructive" />
          ) : (
            <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
          ))}
        <span className="min-w-0 truncate" title={label}>
          {label}
        </span>
        <span className={cn("shrink-0 text-xs", jobStatusClass(job))}>{jobStatusLabel(job)}</span>
        <Duration ms={job.duration_ms ?? undefined} />
        <button
          type="button"
          aria-label={t("act.job_view_log", { name: label })}
          onClick={() => openFile(sessionId, { kind: "resource", uri: job.log_uri })}
          className="-my-1 ml-auto shrink-0 py-1 text-xs text-brand transition-colors hover:text-brand/80"
        >
          {t("act.job_log")}
        </button>
      </div>
    );
  };
  if (blocks.length === 1) return renderRow(blocks[0], true);
  const anyFailed = blocks.some(({ job }) => jobFailed(job));
  const atMs = blocks[0]?.atMs;
  return (
    <div>
      <div className="group/row relative">
        {atMs !== undefined && (
          <span className="pointer-events-none absolute top-1.5 right-full mr-[calc(var(--moc-row-indent,0px)+0.75rem)] hidden whitespace-nowrap text-2xs tabular-nums text-text-tertiary opacity-0 transition-opacity group-hover/row:opacity-100 @min-[56rem]:block">
            {clockTime(atMs)}
          </span>
        )}
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
          className="flex h-7 max-w-full items-center gap-1.5 rounded-md text-left text-ui text-muted-foreground transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform",
              open && "rotate-90",
            )}
          />
          <span className="shrink-0">{t("act.background_tasks")}</span>
          <span className={cn("shrink-0 text-xs", anyFailed ? "text-destructive" : "text-warn")}>
            {t("act.job_issues", { n: blocks.length })}
          </span>
        </button>
      </div>
      <FoldPanel
        open={open}
        longList={blocks.length > FOLD_HEIGHT_LIMIT}
        className="mt-1 ml-[7px] flex flex-col gap-0.5 border-l border-border-subtle pl-3"
      >
        <ThreadWindow
          scope={`jobs:${blocks[0].id}`}
          items={blocks}
          rowKey={keyedActivity}
          gap={2}
          render={(block) => renderRow(block, false)}
        />
      </FoldPanel>
    </div>
  );
}

function AgentReportRow({
  sessionId,
  block,
  axis,
}: {
  sessionId?: string;
  block: Extract<Block, { kind: "agent-message" | "agent-result" }>;
  axis: DetailLevel;
}) {
  const t = useT();
  const parentSessionId = useTranscript((state) =>
    sessionId ? state.bySession[sessionId]?.info.parent_session_id : undefined,
  );
  const result = block.kind === "agent-result";
  const fromParent =
    !result && Boolean(parentSessionId && block.fromId && block.fromId === parentSessionId);
  const [level, setLevel] = useThreadRowState(
    `tools:agent:${block.id}`,
    fromParent ? "hidden" : axis,
  );
  const head = headLines(block.body, BRIEF_BODY_ROWS);
  const lines = level === "full" ? block.body : head.lines.join("\n");
  const delivery = result ? undefined : block.delivery;
  // 点击子代理名称直达主舞台 Full View（同父兄弟原地替换、子代理压栈）。
  const openTargetAgent =
    sessionId && result && block.meta.agent_id
      ? () => navigateToSubagent(sessionId, block.meta.agent_id)
      : sessionId && !result && !fromParent && block.fromId
        ? () => navigateToSubagent(sessionId, block.fromId as string)
        : undefined;
  const failed = result ? block.meta.status === "failed" : delivery === "failed";

  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={result ? t("act.agent_result") : fromParent ? t("act.msg_from_parent") : t("act.irc")}
        target={result ? block.meta.title : fromParent ? undefined : `◀ ${block.from}`}
        onTargetClick={openTargetAgent}
        failed={failed}
        inlineSuffix
        suffix={
          <>
            {/* 子代理结果/投递失败并非工具失败，使用行内静态告警图标。 */}
            {failed && <CircleAlertIcon className="size-3.5 text-destructive" />}
            {result ? (
              <span className="text-xs">
                {block.meta.status}
                {block.meta.sidekick_status && (
                  <span className={cn(block.meta.sidekick_status !== "done" && "text-warn")}>
                    {" · "}
                    {block.meta.sidekick_status}
                  </span>
                )}
              </span>
            ) : delivery ? (
              <span
                className={cn(
                  "text-2xs",
                  delivery === "failed"
                    ? "text-destructive"
                    : delivery === "injected"
                      ? "text-brand"
                      : "text-text-tertiary",
                )}
              >
                {delivery}
              </span>
            ) : null}
          </>
        }
        interactive
        open={level === "full"}
        sticky
        onToggle={() =>
          setLevel(fromParent ? (level === "full" ? "hidden" : "full") : toggledLevel(axis, level))
        }
      />
      <FoldPanel open={level !== "hidden"} className="space-y-1.5 pt-0.5 pb-2">
        <div
          className={cn(
            "rounded-xl bg-code px-3.5 py-2.5 text-ui [--moc-prose-bg:var(--code-bg)]",
            result || fromParent ? "text-foreground" : "text-muted-foreground",
          )}
        >
          {level === "full" && block.history && sessionId ? (
            <FullHistoryText
              sessionId={sessionId}
              source={block.history}
              render={(text) =>
                result ? (
                  <MessageResponse mode="static">{text}</MessageResponse>
                ) : (
                  <PlainLines text={text} />
                )
              }
            />
          ) : result ? (
            <MessageResponse mode="static">{lines}</MessageResponse>
          ) : (
            <PlainLines text={lines} />
          )}
          {level === "brief" && head.hidden > 0 && (
            <button
              type="button"
              onClick={() => setLevel("full")}
              className="mt-1 block text-2xs text-text-tertiary hover:text-foreground"
            >
              {t("act.more_lines", { n: head.hidden })}
            </button>
          )}
        </div>
      </FoldPanel>
    </div>
  );
}

function GoalRoundRow({
  block,
  axis,
  sessionId,
}: {
  block: Extract<Block, { kind: "goal-round" }>;
  axis: DetailLevel;
  sessionId: string;
}) {
  const t = useT();
  const [level, setLevel] = useThreadRowState(`tools:goal:${block.id}`, axis);
  const head = headLines(block.body, BRIEF_BODY_ROWS);
  const lines = level === "full" ? block.body : head.lines.join("\n");
  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={t("act.goal_round", { n: block.round })}
        inlineSuffix
        suffix={<span className="text-2xs text-text-tertiary">{t("act.goal_auto")}</span>}
        interactive
        open={level === "full"}
        sticky
        onToggle={() => setLevel(toggledLevel(axis, level))}
      />
      <FoldPanel open={level !== "hidden"} className="space-y-1.5 pt-0.5 pb-2">
        <div className="rounded-lg bg-code px-3.5 py-2.5 text-sm text-muted-foreground">
          {level === "full" && block.history ? (
            <FullHistoryText
              sessionId={sessionId}
              source={block.history}
              render={(text) => <PlainLines text={text} />}
            />
          ) : (
            <PlainLines text={lines} />
          )}
          {level === "brief" && head.hidden > 0 && (
            <button
              type="button"
              onClick={() => setLevel("full")}
              className="mt-1 block text-2xs text-text-tertiary hover:text-foreground"
            >
              {t("act.more_lines", { n: head.hidden })}
            </button>
          )}
        </div>
      </FoldPanel>
    </div>
  );
}

function SwarmWakeRow({
  block,
  axis,
  sessionId,
}: {
  block: Extract<Block, { kind: "swarm-wake" }>;
  axis: DetailLevel;
  sessionId: string;
}) {
  const t = useT();
  const isBoard = block.wakeKind === "board";
  const [level, setLevel] = useThreadRowState(`tools:swarm:${block.id}`, isBoard ? "hidden" : axis);
  const head = headLines(block.body, BRIEF_BODY_ROWS);
  const lines = level === "full" ? block.body : head.lines.join("\n");
  const verb =
    block.wakeKind === "board"
      ? t("act.swarm_board")
      : block.wakeKind === "brief"
        ? t("act.swarm_brief")
        : t("act.swarm_task");
  const target = isBoard && block.head !== undefined ? `#${block.head}` : undefined;
  const openBoardPost =
    isBoard && block.head !== undefined
      ? () =>
          usePanel
            .getState()
            .focusSwarmPost(rootSessionOf(sessionId), block.head as number, block.swarmId)
      : undefined;
  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={verb}
        target={target}
        onTargetClick={openBoardPost}
        inlineSuffix
        suffix={<span className="text-2xs text-text-tertiary">{t("act.swarm_badge")}</span>}
        interactive
        open={level === "full"}
        sticky
        onToggle={() =>
          setLevel(isBoard ? (level === "full" ? "hidden" : "full") : toggledLevel(axis, level))
        }
      />
      <FoldPanel open={level !== "hidden"} className="space-y-1.5 pt-0.5 pb-2">
        <div className="rounded-lg bg-code px-3.5 py-2.5 text-sm text-muted-foreground">
          {level === "full" && block.history ? (
            <FullHistoryText
              sessionId={sessionId}
              source={block.history}
              render={(text) => <PlainLines text={text} />}
            />
          ) : (
            <PlainLines text={lines} />
          )}
          {level === "brief" && head.hidden > 0 && (
            <button
              type="button"
              onClick={() => setLevel("full")}
              className="mt-1 block text-2xs text-text-tertiary hover:text-foreground"
            >
              {t("act.more_lines", { n: head.hidden })}
            </button>
          )}
        </div>
      </FoldPanel>
    </div>
  );
}

/**
 * 一组连续的活动行。外层 StreamRow 按块稳定 id 挂载（流式新增平滑展开，档位切换不重播入场动画）；
 * 内层行按所属层的档位设 key，全局档位一变就按新档位重建，收回手动展开。
 */
export function ActivityGroup({
  blocks,
  live,
  sessionId,
  animateInitial = false,
}: {
  blocks: Block[];
  live: boolean;
  sessionId: string;
  /** 仅在已运行的轮次中新出现的活动组才对首条也播放展开动画；历史加载与手动展开传 false。 */
  animateInitial?: boolean;
}) {
  const t = useT();
  const thinking = usePrefs((state) => state.thinkingDetail);
  const tools = usePrefs((state) => state.toolDetail);
  const items = useMemo(() => groupActivity(blocks), [blocks]);
  const readyRef = useRef(animateInitial);
  useEffect(() => {
    readyRef.current = true;
  }, []);
  const animateNew = live && readyRef.current;
  const longList = items.length > FOLD_HEIGHT_LIMIT;
  return (
    <div>
      <ThreadWindow
        scope="activity"
        items={items}
        rowKey={activityKey}
        estimate={activityEstimate}
        render={(item) => {
          if (item.kind === "group") {
            return (
              <StreamRow animate={animateNew && !longList} longList={longList}>
                <ToolGroupRow
                  key={tools}
                  name={item.name}
                  tools={item.tools}
                  axis={tools}
                  sessionId={sessionId}
                />
              </StreamRow>
            );
          }
          const block = item.block;
          let row: ReactNode = null;
          switch (block.kind) {
            case "reasoning":
              row = (
                <ReasoningRow
                  key={thinking}
                  block={block}
                  axis={thinking}
                  live={live}
                  sessionId={sessionId}
                />
              );
              break;
            case "tool":
              row = <ToolRow key={tools} tool={block} axis={tools} sessionId={sessionId} sticky />;
              break;
            case "bash":
              row = (
                <ToolRow
                  key={tools}
                  tool={bashAsTool(block)}
                  axis={tools}
                  sessionId={sessionId}
                  sticky
                />
              );
              break;
            case "agent-message":
            case "agent-result":
              row = <AgentReportRow key={tools} sessionId={sessionId} block={block} axis={tools} />;
              break;
            case "goal-round":
              row = <GoalRoundRow key={tools} block={block} axis={tools} sessionId={sessionId} />;
              break;
            case "swarm-wake":
              row = <SwarmWakeRow key={tools} block={block} axis={tools} sessionId={sessionId} />;
              break;
            case "status":
              row = (
                <RowHeader
                  verb={block.label ?? t("verb.status")}
                  target={block.text}
                  interactive={false}
                  open={false}
                  onToggle={() => {}}
                />
              );
              break;
            default:
              return null;
          }
          return (
            <StreamRow animate={animateNew && !longList} longList={longList}>
              {row}
            </StreamRow>
          );
        }}
      />
    </div>
  );
}
