// 执行轨迹：思考、工具、命令逐行排列。每行先是一条标题（图标 · 动作 · 对象 · 尾注），
// 正文按显示档位（隐藏 / 简略 / 完整，见 lib/tool-view.ts）露出；点标题在「完整 ↔
// 当前档位的收起形态」之间切换。全局档位一变，行按新档位重建，手动展开随之收回。

import {
  AlertTriangleIcon,
  ChevronRightIcon,
  CircleAlertIcon,
  CircleXIcon,
  ForwardIcon,
  Loader2Icon,
  type LucideIcon,
} from "lucide-react";
import { type ReactNode, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { MessageResponse } from "@/components/ai-elements/message";
import { ImagePreviewDialog } from "@/components/chat/image-preview-dialog";
import { FOLD_HEIGHT_LIMIT, FoldPanel, StreamRow } from "@/components/chat/live-focus-label";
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
import { parseLinkTarget } from "@/lib/file-target";
import { clockTime, formatDuration } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import {
  jobActive,
  jobFailed,
  jobLabel,
  jobRunState,
  jobStatusClass,
  jobStatusLabel,
  jobUnexpectedPersistentExit,
} from "@/lib/job-view";
import { openSessionSketch } from "@/lib/sketch-actions";
import {
  BRIEF_BODY_ROWS,
  BRIEF_THINKING_ROWS,
  bodyPolicy,
  type DetailLevel,
  groupActivity,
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
import { activitySnippet } from "@/lib/turn";
import { cn } from "@/lib/utils";
import { rpc } from "@/protocol/client";
import type { ImageSource, JobResult } from "@/protocol/types";
import { reanswerAsk } from "@/store/actions";
import { openFile } from "@/store/files";
import { openAgentTab } from "@/store/panel-actions";
import { usePrefs } from "@/store/prefs";
import { useTranscript } from "@/store/transcript";

export function imageSrc(source: ImageSource): string {
  return "Url" in source
    ? source.Url
    : `data:${source.Base64.media_type};base64,${source.Base64.data}`;
}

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

/** 标题行：图标 · 动作 · 对象 · 次级范围 · 尾注；可展开时整行可点。 */
function RowHeader({
  verb,
  target,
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
  return (
    <div
      ref={ref}
      className={cn(
        // 参照 Devin：整行同一档 tertiary 灰、26px 行距，悬停整行提到 muted；「过程」标题保持 muted，高出一级。
        "group/row flex h-6.5 w-full min-w-0 items-center gap-1.5 rounded-md text-left text-ui text-text-tertiary transition-colors",
        interactive && "hover:text-muted-foreground",
        // 钉住时正文从行底滚过，需要不透明背景与层级；嵌套行不钉，避免多层叠头。
        // 位于已展开的「过程」内时，--moc-sticky-top 让出过程标题的高度，两级标题叠放不互相遮挡。
        sticky
          ? "sticky top-[var(--moc-sticky-top,0px)] z-10 scroll-mt-[var(--moc-sticky-top,0px)] bg-background"
          : "relative",
      )}
    >
      <button
        type="button"
        disabled={!interactive}
        aria-label={target ? `${verb} ${target}` : verb}
        aria-expanded={interactive ? open : undefined}
        title={onTargetClick ? undefined : target}
        onClick={() => toggleKeepingHeader(ref.current, Boolean(sticky) && open, onToggle)}
        className="absolute inset-0 rounded-md"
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
            (onTargetClick ? (
              <button
                type="button"
                className="relative max-w-full shrink-0 truncate text-left hover:text-foreground"
                title={targetTitle ?? target}
                onClick={onTargetClick}
              >
                {target}
              </button>
            ) : (
              <span className="max-w-full shrink-0 truncate" title={targetTitle ?? target}>
                {target}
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
            className={cn(
              "size-3.5 text-text-tertiary opacity-0 transition-all group-hover/row:opacity-100",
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

/**
 * 简略档流式中的思考：整段 Markdown 照常渲染（不截断源文本，免得切坏语法），
 * 视口只留末尾 {@link BRIEF_THINKING_ROWS} 行并贴底；内容溢出时顶部渐隐。
 */
function ThinkingTail({ text }: { text: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const [clipped, setClipped] = useState(false);
  // biome-ignore lint/correctness/useExhaustiveDependencies: 流式正文每次增长都要重新贴底
  useLayoutEffect(() => {
    const node = ref.current;
    if (!node) return;
    node.scrollTop = node.scrollHeight;
    setClipped(node.scrollHeight > node.clientHeight + 1);
  }, [text]);
  return (
    <div
      ref={ref}
      className={cn(
        "overflow-hidden",
        clipped && "[mask-image:linear-gradient(to_bottom,transparent,black_1.75rem)]",
      )}
      style={{ maxHeight: `calc(${BRIEF_THINKING_ROWS} * 1.5 * var(--font-size-prose-sm))` }}
    >
      <ThinkingProse text={text} animating />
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

function ReasoningRow({
  block,
  axis,
  live,
}: {
  block: Extract<Block, { kind: "reasoning" }>;
  axis: DetailLevel;
  live: boolean;
}) {
  const t = useT();
  const [level, setLevel] = useState(axis);
  const streaming = live && block.durationMs === undefined;
  const now = useNow(streaming);
  const hasText = block.text.trim().length > 0;
  const elapsedMs =
    streaming && block.startedAt !== undefined ? Math.max(0, now - block.startedAt) : undefined;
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
    <ThinkingProse text={block.text} animating={streaming} />
  ) : level === "brief" && streaming ? (
    <ThinkingTail text={block.text} />
  ) : null;
  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={verb}
        target={body || level === "hidden" ? undefined : activitySnippet(block, 160)}
        pulse={streaming}
        interactive={hasText}
        open={level === "full"}
        sticky={hasText}
        inlineSuffix
        onToggle={() => setLevel(toggledLevel(axis, level))}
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

/** 把工具块自身 diff（不含子调用）的行数累加进 total。 */
function addDiffTotals(tools: readonly ToolBlock[], total: DiffTotal): DiffTotal {
  for (const tool of tools) {
    for (const file of tool.diff?.files ?? []) {
      const stats = diffStats(file);
      total.added += stats.added;
      total.removed += stats.removed;
    }
  }
  return total;
}

/** 本轮全部工具（含子调用）的改动行数合计：过程标题的 +N −M。 */
export function turnDiffTotal(blocks: readonly Block[]): DiffTotal {
  const total = { added: 0, removed: 0 };
  const visit = (tools: readonly ToolBlock[]) => {
    addDiffTotals(tools, total);
    for (const tool of tools) visit(tool.children);
  };
  visit(blocks.filter((block): block is ToolBlock => block.kind === "tool"));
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
function ToolErrorBadge({ text }: { text: string }) {
  return (
    <HintBadge tone="error" icon={CircleAlertIcon} ariaLabel={text.split("\n", 1)[0] ?? ""}>
      <pre className="max-h-80 overflow-auto px-3 py-2 font-mono whitespace-pre-wrap [overflow-wrap:anywhere]">
        {text}
      </pre>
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

function ToolRow({
  tool,
  axis,
  sessionId,
  sticky,
}: {
  tool: ToolBlock;
  axis: DetailLevel;
  sessionId: string;
  /** 仅顶层行钉住标题；嵌套子工具与合并组成员由各自的组头承载折叠入口。 */
  sticky?: boolean;
}) {
  const t = useT();
  const inheritedNotices = useAncestorNotices();
  const [level, setLevel] = useState(axis);
  const childrenReadyRef = useRef(false);
  useEffect(() => {
    childrenReadyRef.current = true;
  }, []);
  const now = useNow(Boolean(tool.job && jobActive(tool.job)));
  const args = parseArgs(tool.arguments);
  const headline = toolHeadline(tool);
  const target =
    tool.job && tool.job.origin !== "foreground" ? jobLabel(tool.job) : headline.target;
  const forwardHint = preferBuiltinHint(tool);
  const blockedRedirect = forwardHint?.mode === "blocked";
  const failed = toolFailed(tool) && !blockedRedirect;
  const failureText = failed ? toolFailureText(tool) : undefined;
  const warnings = toolWarnings(tool, inheritedNotices);
  const interactive =
    toolExpandable(tool) &&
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
    const owner =
      useTranscript.getState().bySession[sessionId]?.info.parent_session_id || sessionId;
    openAgentTab(owner, agentId);
  };
  const body = toolBody(tool, level, () => setLevel("full"), openAgent);
  // read / edit / write 的目标路径可点击：在文件分页打开（read 带 offset 行号）。
  const targetClick = (() => {
    if (tool.preview || (tool.name !== "read" && tool.name !== "edit" && tool.name !== "write"))
      return undefined;
    const target = headline.target;
    if (!target) return undefined;
    return () => {
      const cwd = useTranscript.getState().bySession[sessionId]?.info.cwd ?? "";
      const parsed = parseLinkTarget(target, cwd);
      const offset = tool.name === "read" ? argOffset(tool) : undefined;
      if (parsed) openFile(sessionId, parsed.target, { line: parsed.line ?? offset });
    };
  })();
  // 单目标子代理工具在行尾提供 Open 入口直达侧面板，不与点击行头展开/收起冲突。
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
  // wait_agent / sidekick 的进度行已由 toolBody 渲染，避免在 ToolExtras 中重复展示。
  const showExtraProgress =
    tool.name !== "wait_agent" && tool.name !== "sidekick" && Boolean(tool.progress?.length);
  const extras =
    level !== "hidden" &&
    (level === "full" || bodyPolicy(tool.name) !== "summary" || tool.name === "web_fetch") &&
    (tool.images.length > 0 || showExtraProgress);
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
  const [reasking, setReasking] = useState(false);
  const reask = () => {
    if (reasking) return;
    setReasking(true);
    void reanswerAsk(sessionId, tool.toolCallId).finally(() => setReasking(false));
  };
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
    <Button
      type="button"
      variant="ghost"
      size="xs"
      disabled={reasking}
      className="h-auto rounded px-1 text-2xs text-brand hover:bg-brand/10 hover:text-brand"
      onClick={(event) => {
        event.stopPropagation();
        reask();
      }}
    >
      {t("act.reask")}
    </Button>
  ) : targetAgentId ? (
    <Button
      type="button"
      variant="ghost"
      size="xs"
      className="h-auto rounded px-1 text-2xs text-brand hover:bg-brand/10 hover:text-brand"
      onClick={(event) => {
        event.stopPropagation();
        openAgent(targetAgentId);
      }}
    >
      {t("sb.open")}
    </Button>
  ) : undefined;
  const isFileTool = tool.name === "read" || tool.name === "edit" || tool.name === "write";
  const displayTarget =
    isFileTool && headline.target
      ? headline.target
          .replace(/[\\/]+$/, "")
          .split(/[\\/]/)
          .pop() || headline.target
      : target;
  return (
    <div>
      <RowHeader
        atMs={sticky ? tool.atMs : undefined}
        verb={headline.verb ?? toolDisplayName(tool.name, args)}
        // 文件类工具在预览期与执行后统一只显示文件名（含行范围），避免预览切执行时标题跳宽；完整路径放悬停提示。
        target={displayTarget}
        targetTitle={isFileTool && headline.target ? headline.target : undefined}
        scope={headline.scope}
        failed={failed}
        warn={blockedRedirect}
        pulse={tool.status === "generating"}
        suffix={toolSuffix(
          tool,
          headline.stat,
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
              {failureText && <ToolErrorBadge text={failureText} />}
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
          <ToolExtras tool={tool} sessionId={sessionId} showProgress={showExtraProgress} />
        )}
      </FoldPanel>
      {tool.children.length > 0 && (
        <NoticeScope result={tool.result}>
          <TreeBranchList>
            {tool.children.map((child, index) => (
              <StreamRow
                key={child.id}
                animate={tool.status === "running" && childrenReadyRef.current}
                longList={tool.children.length > FOLD_HEIGHT_LIMIT}
              >
                <TreeBranchItem isLast={index === tool.children.length - 1}>
                  <ToolRow key={axis} tool={child} axis={axis} sessionId={sessionId} />
                </TreeBranchItem>
              </StreamRow>
            ))}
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
}: {
  tool: ToolBlock;
  sessionId: string;
  showProgress: boolean;
}) {
  const t = useT();
  const [preview, setPreview] = useState<string | null>(null);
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
                onClick={() => {
                  const owner =
                    useTranscript.getState().bySession[sessionId]?.info.parent_session_id ||
                    sessionId;
                  openAgentTab(owner, row.agent_id);
                }}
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
      {tool.images.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {tool.images.map((image, index) => {
            const src = imageSrc(image);
            return (
              <button
                // biome-ignore lint/suspicious/noArrayIndexKey: 工具结果的图片列表只读不重排，且没有稳定 id
                key={index}
                type="button"
                onClick={() => setPreview(src)}
                className="cursor-zoom-in overflow-hidden rounded-lg bg-code transition-opacity hover:opacity-90"
              >
                <img
                  src={src}
                  alt={t("act.tool_image")}
                  className="max-h-48 max-w-[240px] object-contain"
                />
              </button>
            );
          })}
        </div>
      )}
      {preview !== null && (
        <ImagePreviewDialog
          open
          src={preview}
          alt={t("act.tool_image")}
          title={t("act.tool_image")}
          onOpenChange={(open) => !open && setPreview(null)}
          onAnnotate={() => {
            const src = preview;
            setPreview(null);
            openSessionSketch(sessionId, { backgroundImage: { src } });
          }}
        />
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

function ToolGroupRow({
  name,
  tools,
  axis,
  sessionId,
}: {
  name: string;
  tools: ToolBlock[];
  axis: DetailLevel;
  sessionId: string;
}) {
  const t = useT();
  const inheritedNotices = useAncestorNotices();
  const failedCount = tools.filter(toolFailed).length;
  const groupWarnings = toolGroupWarnings(tools, inheritedNotices);
  const [open, setOpen] = useState(axis === "full" || failedCount > 0);
  const allPreview = tools.every((tool) => Boolean(tool.preview));
  const running = tools.some((tool) => tool.status === "running" || Boolean(tool.preview));
  const summary = toolGroupSummary(name, tools);
  const verb = toolDisplayName(name);
  return (
    <div>
      <RowHeader
        atMs={tools[0]?.atMs}
        verb={verb}
        target={summary.target}
        targetTitle={summary.targetTitle}
        failed={failedCount > 0}
        pulse={allPreview && tools.some((tool) => tool.status === "generating")}
        interactive
        open={open}
        sticky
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
            <Loader2Icon className="size-3 animate-spin text-text-tertiary" />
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
          {tools.map((tool, index) => (
            <TreeBranchItem key={`${tool.id}:${axis}`} isLast={index === tools.length - 1}>
              <ToolRow tool={tool} axis={axis} sessionId={sessionId} />
            </TreeBranchItem>
          ))}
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
  const [open, setOpen] = useState(false);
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
          onClick={() => setOpen((value) => !value)}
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
        {blocks.map((block) => renderRow(block, false))}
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
  const [level, setLevel] = useState<DetailLevel>(fromParent ? "hidden" : axis);
  const head = headLines(block.body, BRIEF_BODY_ROWS);
  const lines = level === "full" ? block.body : head.lines.join("\n");
  const delivery = result ? undefined : block.delivery;
  // 面板挂靠在顶层/父会话下：主会话内点击子代理名、或子代理内点击兄弟代理名均可直达侧面板。
  const panelOwner = parentSessionId || sessionId;
  const openTargetAgent =
    panelOwner && result && block.meta.agent_id
      ? () => openAgentTab(panelOwner, block.meta.agent_id)
      : panelOwner && !result && !fromParent && block.fromId
        ? () => openAgentTab(panelOwner, block.fromId as string)
        : undefined;
  const failed = result ? block.meta.status === "failed" : delivery === "failed";

  return (
    <div>
      <RowHeader
        atMs={block.atMs}
        verb={result ? t("act.agent_result") : fromParent ? t("act.msg_from_parent") : t("act.irc")}
        target={result ? block.meta.title : fromParent ? undefined : `◀ ${block.from}`}
        action={
          openTargetAgent ? (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              className="h-auto rounded px-1 text-2xs text-brand hover:bg-brand/10 hover:text-brand"
              onClick={(event) => {
                event.stopPropagation();
                openTargetAgent();
              }}
            >
              {t("sb.open")}
            </Button>
          ) : undefined
        }
        failed={failed}
        inlineSuffix
        suffix={
          <>
            {/* 子代理结果/投递失败不是工具失败，沿用行内静态告警图标。 */}
            {failed && <CircleAlertIcon className="size-3.5 text-destructive" />}
            {result ? (
              <span className="text-xs">{block.meta.status}</span>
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
          {result ? (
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
}: {
  block: Extract<Block, { kind: "goal-round" }>;
  axis: DetailLevel;
}) {
  const t = useT();
  const [level, setLevel] = useState(axis);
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
          <PlainLines text={lines} />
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
      {items.map((item) => {
        if (item.kind === "group") {
          return (
            <StreamRow key={item.id} animate={animateNew} longList={longList}>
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
            row = <ReasoningRow key={thinking} block={block} axis={thinking} live={live} />;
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
            row = <GoalRoundRow key={tools} block={block} axis={tools} />;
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
          <StreamRow key={block.id} animate={animateNew} longList={longList}>
            {row}
          </StreamRow>
        );
      })}
    </div>
  );
}
