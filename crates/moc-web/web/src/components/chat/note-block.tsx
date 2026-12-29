// 本地命令便签（Note）与上下文压缩分隔条。
// 视觉严格遵循 DESIGN.md：外层灰托盘（--composer-tray）+ 内嵌净面卡（bg-card + 发丝轮廓）与同心圆角（16px / 10px），
// 顶栏与正文左缘对齐、操作钮悬停显影、数字 tabular-nums、语义色只标真正有区分度的异常/状态。

import {
  ArrowUpRightIcon,
  CheckCircle2Icon,
  CheckIcon,
  ChevronRightIcon,
  CircleXIcon,
  CopyIcon,
  Loader2Icon,
} from "lucide-react";
import { Fragment, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { MessageResponse } from "@/components/ai-elements/message";
import { CopyButton } from "@/components/chat/tool-views";
import { IconButton } from "@/components/common/icon-button";
import { FoldPanel } from "@/components/common/motion";
import { PlainLines } from "@/components/common/plain-lines";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
  useHasTooltipProvider,
} from "@/components/ui/tooltip";
import { clockTime, formatBytes, formatDuration, formatTokens, localDateTime } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import type { Block, NoteBlock, SkillsCompactNoteData } from "@/lib/transcript-model";
import { findNote } from "@/lib/transcript-notes";
import { cn } from "@/lib/utils";
import type {
  CompactStage,
  SessionDebugInfoResult,
  SessionInspectResult,
  SessionLogState,
  SessionSpaceStats,
  ToolUsageCounts,
} from "@/protocol/types";
import { revealDir, revealSessionNamespace } from "@/store/files";
import { openSession } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";

/** Markdown / 纯文本长输出默认折叠高度阈值（与 max-h-80 对齐）。 */
const LONG_BODY_MAX_PX = 320;

/** 成功率百分比（与 core `debug_info::Counts::rate` 同口径：四舍五入至 0.1%）。 */
function successRate(counts: ToolUsageCounts): { label: string; percent: number | null } {
  const finished = counts.completed + counts.error;
  if (finished === 0) return { label: "—", percent: null };
  const tenths = Math.floor((counts.completed * 1000 + Math.floor(finished / 2)) / finished);
  return {
    label: `${Math.floor(tenths / 10)}.${tenths % 10}%`,
    percent: tenths / 10,
  };
}

function kpiRateTextClass(percent: number | null): string {
  if (percent === null) return "text-text-tertiary";
  if (percent < 80) return "text-destructive";
  if (percent < 95) return "text-warn";
  return "text-foreground";
}

/**
 * 展示压缩步骤名：仅裁剪历史时检查点的 `method` 会保留上一份摘要载体，
 * 优先取阶段链 `stages` 中的实际步骤名，无阶段链且 `full === false` 时回退 `"shake"`。
 */
function compactionMethodLabel(
  method: string | undefined,
  full: boolean | null | undefined,
  stages: CompactStage[] | undefined,
): string | undefined {
  if (stages && stages.length > 0) return stages.map((stage) => stage.method).join(" → ");
  return full === false ? "shake" : method;
}

function rowRateTextClass(percent: number | null): string {
  if (percent === null) return "text-text-tertiary";
  if (percent < 80) return "font-medium text-destructive";
  if (percent < 95) return "font-medium text-warn";
  return "text-muted-foreground";
}

/** 紧凑展示创建与更新时间范围（分钟精度；完整秒级时间保留在 tooltip）。 */
function compactTimeRange(createdMs: number, updatedMs: number): string {
  const created = localDateTime(createdMs);
  const updated = localDateTime(updatedMs);
  if (created === "—") return updated === "—" ? "—" : updated.slice(0, 16);
  const c = created.slice(0, 16);
  if (updated === "—") return c;
  const u = updated.slice(0, 16);
  if (c === u) return c;
  if (c.slice(0, 10) === u.slice(0, 10)) return `${c} → ${u.slice(11)}`;
  if (c.slice(0, 4) === u.slice(0, 4)) return `${c} → ${u.slice(5)}`;
  return `${c} → ${u}`;
}

function collapsedSummary(block: NoteBlock): string {
  if (block.loading && !block.body) return t("note.loading");
  switch (block.body?.kind) {
    case "debug-info": {
      const { total, compactions } = block.body.data;
      return t("note.debug_summary", {
        calls: total.calls,
        rate: successRate(total).label,
        compactions,
      });
    }
    case "session-inspect": {
      const data = block.body.data;
      return `${data.title || data.id} · ${formatBytes(data.own.bytes)}`;
    }
    case "skills-compact": {
      const data = block.body.data;
      if (data.phase === "done" && data.result) return data.result.message;
      if (data.phase === "error" && data.error) return data.error;
      return block.text;
    }
    default: {
      const firstLine = block.text.trim().split("\n")[0] ?? "";
      return firstLine.length > 96 ? `${firstLine.slice(0, 96)}…` : firstLine;
    }
  }
}

/** 轻量头部复制按钮：复刻 CopyButton 1.2s 绿勾反馈，对齐 IconButton 触控尺寸。 */
function HeaderCopyButton({ text }: { text: string }) {
  const t = useT();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    [],
  );

  return (
    <IconButton
      label={t("note.copy")}
      size="xs"
      className="text-text-tertiary"
      onClick={(event) => {
        event.stopPropagation();
        void navigator.clipboard.writeText(text);
        setCopied(true);
        if (timerRef.current !== null) window.clearTimeout(timerRef.current);
        timerRef.current = window.setTimeout(() => {
          timerRef.current = null;
          setCopied(false);
        }, 1200);
      }}
    >
      {copied ? <CheckIcon className="text-success" /> : <CopyIcon />}
    </IconButton>
  );
}

/** 超长通用输出容器：超过阈值时底部柔和渐隐并提供就地展开/收起。 */
function CollapsibleBody({ contentKey, children }: { contentKey: string; children: ReactNode }) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const [overflows, setOverflows] = useState(false);
  const contentRef = useRef<HTMLDivElement>(null);

  // biome-ignore lint/correctness/useExhaustiveDependencies: 正文变化时重新测量是否超出默认展示高度
  useLayoutEffect(() => {
    const node = contentRef.current;
    if (!node) {
      setOverflows(false);
      return;
    }
    const measure = () => {
      setOverflows(node.scrollHeight > LONG_BODY_MAX_PX + 8);
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [contentKey]);

  const clipped = overflows && !expanded;

  return (
    <div>
      <div
        className={cn(
          clipped &&
            "max-h-80 overflow-hidden [mask-image:linear-gradient(to_bottom,black_74%,transparent)]",
        )}
      >
        <div ref={contentRef}>{children}</div>
      </div>
      {overflows && (
        <button
          type="button"
          onClick={() => setExpanded((value) => !value)}
          className="mt-2 inline-flex items-center text-xs text-text-tertiary transition-colors hover:text-foreground"
        >
          {expanded ? t("note.show_less") : t("note.show_more")}
        </button>
      )}
    </div>
  );
}

/**
 * 本地命令便签主容器：外层灰托盘 + 内嵌净面卡，是对话流中按触发时刻定位的只读快照，可折叠、可复制。
 * 折叠状态写回块数据：虚拟列表卸载行后仍保持，且下一条用户消息落入时自动收起未手动切换过的便签。
 */
export function NoteBlockCard({ sessionId, block }: { sessionId: string; block: NoteBlock }) {
  const t = useT();
  const open = block.open ?? true;
  const isError = block.tone === "error";
  const label = block.command ?? block.title ?? "Note";
  const summary = !open ? collapsedSummary(block) : undefined;
  const toggle = () =>
    useTranscript.getState().mutate(sessionId, (view) => {
      const target = findNote(view, block.id);
      if (target) target.open = !open;
    });

  return (
    <div
      role="status"
      data-note-command={block.command}
      className="group/note rounded-[16px] bg-[var(--composer-tray)] p-1.5"
    >
      {/* 顶栏左内边距与下方内卡（px-3.5）完全对齐，命令名左缘与正文左缘保持同一纵线。 */}
      <div className="flex min-h-8 items-center gap-2 py-0.5 pr-1.5 pl-3.5">
        <button
          type="button"
          aria-expanded={open}
          title={t("note.local_hint")}
          onClick={toggle}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left transition-colors hover:text-foreground"
        >
          <span
            className={cn(
              "shrink-0 font-mono text-xs font-medium",
              isError ? "text-destructive" : "text-foreground",
            )}
          >
            {label}
          </span>
          {block.loading && (
            <Loader2Icon className="size-3 shrink-0 animate-spin text-text-tertiary" />
          )}
          {summary ? (
            <span className="min-w-0 truncate text-xs text-text-tertiary">{summary}</span>
          ) : (
            <>
              <span aria-hidden="true" className="text-2xs text-text-tertiary/60">
                ·
              </span>
              <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
                {clockTime(block.atMs)}
              </span>
            </>
          )}
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary/80 motion-safe:transition-transform",
              open && "rotate-90",
            )}
          />
        </button>

        {block.text.trim().length > 0 && (
          <div className="flex shrink-0 items-center opacity-0 transition-opacity duration-150 group-hover/note:opacity-100 group-focus-within/note:opacity-100 pointer-coarse:opacity-100">
            <HeaderCopyButton text={block.text} />
          </div>
        )}
      </div>

      <FoldPanel open={open}>
        <div className="mt-0.5 rounded-lg bg-card px-3.5 py-3 ring-1 ring-inset ring-border-subtle">
          <NoteBodyContent sessionId={sessionId} block={block} />
        </div>
      </FoldPanel>
    </div>
  );
}

function NoteBodyContent({ sessionId, block }: { sessionId: string; block: NoteBlock }) {
  const t = useT();
  if (block.loading && !block.body) {
    return (
      <div className="flex items-center gap-2 py-0.5 text-xs text-text-tertiary">
        <Loader2Icon className="size-3.5 animate-spin" />
        <span>{t("note.loading")}</span>
      </div>
    );
  }
  switch (block.body?.kind) {
    case "debug-info":
      return <DebugInfoView data={block.body.data} />;
    case "session-inspect":
      return <SessionInspectView sessionId={sessionId} data={block.body.data} />;
    case "skills-compact":
      return <SkillsCompactView data={block.body.data} />;
    case "markdown":
      return (
        <CollapsibleBody contentKey={block.body.text}>
          <div className="[--moc-prose-bg:var(--card)] [--moc-prose-color:var(--foreground)] [--moc-prose-size:var(--font-size-ui)]">
            <MessageResponse sessionId={sessionId} mode="static">
              {block.body.text}
            </MessageResponse>
          </div>
        </CollapsibleBody>
      );
    case "plain":
      return (
        <CollapsibleBody contentKey={block.body.text}>
          <div
            className={cn(
              "text-ui leading-relaxed",
              block.tone === "error" ? "text-destructive" : "text-foreground/90",
            )}
          >
            <PlainLines text={block.body.text} />
          </div>
        </CollapsibleBody>
      );
    default:
      return (
        <CollapsibleBody contentKey={block.text}>
          <div
            className={cn(
              "text-ui leading-relaxed",
              block.tone === "error" ? "text-destructive" : "text-foreground/90",
            )}
          >
            <PlainLines text={block.text} />
          </div>
        </CollapsibleBody>
      );
  }
}

// ---------- /debuginfo 摘要指标 + 极简明细表 ----------

function CountCell({
  value,
  tone = "default",
  dashZero = false,
}: {
  value: number;
  tone?: "default" | "muted" | "error" | "warn" | "brand";
  dashZero?: boolean;
}) {
  const zero = value === 0;
  return (
    <td
      className={cn(
        "py-1.5 pl-3 text-right text-xs tabular-nums whitespace-nowrap",
        zero
          ? dashZero
            ? "text-text-tertiary/45"
            : "text-text-tertiary/65"
          : tone === "error"
            ? "font-medium text-destructive"
            : tone === "warn"
              ? "font-medium text-warn"
              : tone === "brand"
                ? "font-medium text-brand"
                : tone === "muted"
                  ? "text-muted-foreground"
                  : "text-foreground",
      )}
    >
      {zero && dashZero ? "—" : value.toLocaleString()}
    </td>
  );
}

function DebugCompactions({
  data,
  inline = false,
}: {
  data: SessionDebugInfoResult;
  inline?: boolean;
}) {
  const t = useT();
  const hasProvider = useHasTooltipProvider();
  const history = data.compaction_history;
  const hasHistory = hasProvider && !!history?.length;
  const content = (
    <div tabIndex={hasHistory ? 0 : undefined} className={cn(hasHistory && "cursor-default")}>
      {inline ? (
        <span className="tabular-nums">{t("note.debug_compactions", { n: data.compactions })}</span>
      ) : (
        <>
          <div className="text-2xs text-text-tertiary">{t("note.debug_kpi_compactions")}</div>
          <div className="mt-0.5 font-mono text-ui font-medium tabular-nums text-foreground">
            {data.compactions.toLocaleString()}
          </div>
        </>
      )}
    </div>
  );
  if (!hasProvider || !history?.length) return content;

  return (
    <Tooltip>
      <TooltipTrigger asChild>{content}</TooltipTrigger>
      <TooltipContent
        side="top"
        align="end"
        collisionPadding={12}
        className="max-h-[min(20rem,var(--radix-tooltip-content-available-height))] max-w-[calc(100vw-1.5rem)] overflow-auto"
      >
        <ol className="flex flex-col gap-1 tabular-nums">
          {history.map((record, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: 压缩记录属于只读快照，按发生顺序固定排列
            <li key={index}>
              {compactionMethodLabel(record.method, record.full, record.stages)} ·{" "}
              {record.tokens_before.toLocaleString()} → {record.tokens_after.toLocaleString()}{" "}
              tokens
              {record.duration_ms != null && ` · ${formatDuration(record.duration_ms)}`}
            </li>
          ))}
        </ol>
      </TooltipContent>
    </Tooltip>
  );
}

function DebugInfoView({ data }: { data: SessionDebugInfoResult }) {
  const t = useT();
  const showDenied = data.total.denied > 0;
  const showCancelled = data.total.cancelled > 0;
  const showPending = data.total.pending > 0;
  const totalRate = successRate(data.total);

  if (data.tools.length === 0) {
    return (
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-text-tertiary">
        <span>{t("note.debug_empty")}</span>
        <DebugCompactions data={data} inline />
      </div>
    );
  }

  return (
    <div className="space-y-3">
      {/* 顶部三格核心指标：与 UsageTab 同款 bg-code 浅凹面，在浅/深色 bg-card 内均清晰成层 */}
      <div className="grid grid-cols-3 gap-2 rounded-lg bg-code px-3 py-2.5">
        <div>
          <div className="text-2xs text-text-tertiary">{t("note.debug_kpi_calls")}</div>
          <div className="mt-0.5 flex flex-wrap items-baseline gap-x-1.5 font-mono text-ui font-medium tabular-nums text-foreground">
            <span>{data.total.calls.toLocaleString()}</span>
            <span className="font-sans text-2xs font-normal text-text-tertiary">
              · {t("note.debug_tools_count", { n: data.tools.length })}
            </span>
          </div>
        </div>
        <div>
          <div className="text-2xs text-text-tertiary">{t("note.debug_kpi_success")}</div>
          <div
            className={cn(
              "mt-0.5 font-mono text-ui font-medium tabular-nums",
              kpiRateTextClass(totalRate.percent),
            )}
          >
            {totalRate.label}
          </div>
        </div>
        <DebugCompactions data={data} />
      </div>

      <div className="overflow-x-auto">
        <table className="w-full border-separate border-spacing-0">
          <thead>
            <tr className="text-2xs font-medium text-text-tertiary">
              <th className="border-b border-border-subtle pb-1.5 pl-2 text-left font-medium">
                {t("note.debug_col_tool")}
              </th>
              <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                {t("note.debug_col_calls")}
              </th>
              <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                {t("note.debug_col_ok")}
              </th>
              <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                {t("note.debug_col_failed")}
              </th>
              {showDenied && (
                <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                  {t("note.debug_col_denied")}
                </th>
              )}
              {showCancelled && (
                <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                  {t("note.debug_col_cancelled")}
                </th>
              )}
              {showPending && (
                <th className="border-b border-border-subtle pb-1.5 pl-3 text-right font-medium">
                  {t("note.debug_col_pending")}
                </th>
              )}
              <th className="border-b border-border-subtle pr-2 pb-1.5 pl-4 text-right font-medium">
                {t("note.debug_col_success")}
              </th>
            </tr>
          </thead>
          <tbody>
            {data.tools.map((row) => {
              const rate = successRate(row.counts);
              return (
                <tr key={row.name} className="transition-colors hover:bg-surface-hover">
                  <td className="max-w-52 truncate rounded-l-md py-1.5 pl-2 font-mono text-xs text-foreground">
                    <span title={row.name}>{row.name}</span>
                  </td>
                  <CountCell value={row.counts.calls} />
                  <CountCell value={row.counts.completed} tone="muted" />
                  <CountCell value={row.counts.error} tone="error" dashZero />
                  {showDenied && <CountCell value={row.counts.denied} tone="warn" dashZero />}
                  {showCancelled && <CountCell value={row.counts.cancelled} tone="warn" dashZero />}
                  {showPending && <CountCell value={row.counts.pending} tone="brand" dashZero />}
                  <td
                    className={cn(
                      "rounded-r-md py-1.5 pr-2 pl-4 text-right text-xs tabular-nums whitespace-nowrap",
                      rowRateTextClass(rate.percent),
                    )}
                  >
                    {rate.label}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

// ---------- /session 结构化身份与存储视图 ----------

function logStateText(state: SessionLogState): string | null {
  switch (state) {
    case "present":
      return null;
    case "not_written":
      return t("note.sess_log_not_written");
    case "not_file":
      return t("note.sess_log_not_file");
    case "unreadable":
      return t("note.sess_log_unreadable");
  }
}

function SpaceSummary({ space }: { space: SessionSpaceStats }) {
  const t = useT();
  return (
    <span className="inline-flex items-baseline gap-2 tabular-nums">
      <span className="text-text-tertiary">{t("note.sess_files", { n: space.files })}</span>
      <span
        className={cn(
          "min-w-16 text-right",
          space.bytes > 0 ? "font-medium text-foreground" : "text-text-tertiary",
        )}
      >
        {formatBytes(space.bytes)}
      </span>
      {space.incomplete && <span className="text-warn">({t("note.sess_incomplete")})</span>}
    </span>
  );
}

/** 可直接点击复制的会话 ID 胶囊，替代裸露常驻复制按钮。 */
function CopyIdChip({ id }: { id: string }) {
  const t = useT();
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(
    () => () => {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
    },
    [],
  );

  return (
    <button
      type="button"
      title={`${t("note.sess_copy_id")} · ${id}`}
      onClick={() => {
        void navigator.clipboard.writeText(id);
        setCopied(true);
        if (timerRef.current !== null) window.clearTimeout(timerRef.current);
        timerRef.current = window.setTimeout(() => {
          timerRef.current = null;
          setCopied(false);
        }, 1200);
      }}
      className="inline-flex max-w-full items-center gap-1 rounded-md bg-accent/70 px-1.5 py-0.5 font-mono text-2xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
    >
      <span className="truncate">{id}</span>
      {copied ? (
        <CheckIcon className="size-3 shrink-0 text-success" />
      ) : (
        <CopyIcon className="size-3 shrink-0 opacity-65" />
      )}
    </button>
  );
}

/** 路径槽单行：固定标签列左对齐，路径等宽截断，复制按钮仅在悬停/聚焦/触屏显影。 */
function PathRow({
  label,
  copyValue,
  children,
}: {
  label: string;
  copyValue: string;
  children: ReactNode;
}) {
  return (
    <div className="group/path flex items-center gap-2 rounded-md px-2 py-1 text-xs transition-colors hover:bg-surface-hover">
      <span className="w-24 shrink-0 truncate text-text-tertiary">{label}</span>
      <div className="flex min-w-0 flex-1 items-center gap-1.5">{children}</div>
      <div className="shrink-0 opacity-0 transition-opacity group-hover/path:opacity-100 group-focus-within/path:opacity-100 pointer-coarse:opacity-100">
        <CopyButton text={copyValue} />
      </div>
    </div>
  );
}

/** 将 `Plans · local://` 拆为主标签与等宽 URI 后缀，保持服务端本地化文案同时拉开视觉层次。 */
function GroupLabel({ label, active }: { label: string; active: boolean }) {
  const sep = label.indexOf(" · ");
  if (sep < 0) {
    return (
      <span
        className={cn("truncate", active ? "font-medium text-foreground" : "text-muted-foreground")}
      >
        {label}
      </span>
    );
  }
  const head = label.slice(0, sep);
  const uri = label.slice(sep + 3);
  return (
    <span className="inline-flex min-w-0 items-baseline gap-1.5">
      <span
        className={cn("truncate", active ? "font-medium text-foreground" : "text-muted-foreground")}
      >
        {head}
      </span>
      <span className="truncate font-mono text-2xs text-text-tertiary">{uri}</span>
    </span>
  );
}

function groupHeadName(label: string): string {
  const sep = label.indexOf(" · ");
  return sep < 0 ? label : label.slice(0, sep);
}

function SessionInspectView({
  sessionId,
  data,
}: {
  sessionId: string;
  data: SessionInspectResult;
}) {
  const t = useT();
  const [emptyOpen, setEmptyOpen] = useState(false);
  const stateLabel = logStateText(data.transcript_state);
  const showChildren = data.children.files > 0 || data.children.incomplete;
  const showCache = data.cache.files > 0 || data.cache.incomplete;

  const activeGroups = data.groups.filter(
    (group) => group.space.files > 0 || group.space.bytes > 0 || group.space.incomplete,
  );
  const emptyGroups = data.groups.filter(
    (group) => group.space.files === 0 && group.space.bytes === 0 && !group.space.incomplete,
  );
  const anyActiveClickable = activeGroups.some((group) => Boolean(group.resource_uri));
  const showFooterBar = emptyGroups.length > 0 || showChildren || showCache;

  const timeTooltip = `${t("note.sess_created")}: ${localDateTime(data.created_at_ms)}\n${t("note.sess_updated")}: ${localDateTime(data.updated_at_ms)}`;

  return (
    <div className="space-y-3">
      {/* 顶部身份摘要：会话标题 + 点击复制 ID + 时间范围 + 自身持久存储总计 */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 flex-1 space-y-1">
          <div className="truncate text-ui font-medium text-foreground" title={data.title}>
            {data.title}
          </div>
          <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <CopyIdChip id={data.id} />
            <span className="text-2xs tabular-nums text-text-tertiary" title={timeTooltip}>
              {compactTimeRange(data.created_at_ms, data.updated_at_ms)}
            </span>
          </div>
          {(data.parent_session_id || data.forked_from) && (
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-0.5 text-2xs text-text-tertiary">
              {data.parent_session_id && (
                <span className="inline-flex min-w-0 items-center gap-1">
                  <span className="shrink-0">{t("note.sess_parent")}</span>
                  <button
                    type="button"
                    title={t("note.sess_open_session", { id: data.parent_session_id })}
                    onClick={() => void openSession(data.parent_session_id as string)}
                    className="truncate font-mono text-brand hover:underline"
                  >
                    {data.parent_session_id}
                  </button>
                </span>
              )}
              {data.forked_from && (
                <span className="inline-flex min-w-0 items-center gap-1">
                  <span className="shrink-0">{t("note.sess_forked")}</span>
                  <button
                    type="button"
                    title={t("note.sess_open_session", { id: data.forked_from })}
                    onClick={() => void openSession(data.forked_from as string)}
                    className="truncate font-mono text-brand hover:underline"
                  >
                    {data.forked_from}
                  </button>
                </span>
              )}
            </div>
          )}
        </div>

        <div
          className="shrink-0 text-right"
          title={`${t("note.sess_own")} · ${t("note.sess_footer")}`}
        >
          <div className="font-mono text-ui font-medium tabular-nums text-foreground">
            {formatBytes(data.own.bytes)}
          </div>
          <div className="text-2xs tabular-nums text-text-tertiary">
            {t("note.sess_files", { n: data.own.files })}
            {data.own.incomplete && (
              <span className="ml-1 text-warn">({t("note.sess_incomplete")})</span>
            )}
          </div>
        </div>
      </div>

      {/* 统一路径槽：工作目录、会话日志、附属目录同字号对齐，复制按钮悬停显影 */}
      <div className="space-y-0.5 rounded-lg bg-code p-1.5">
        <PathRow label={t("note.sess_cwd")} copyValue={data.cwd}>
          <button
            type="button"
            title={`${data.cwd} · ${t("note.sess_open_dir")}`}
            onClick={() => revealDir(sessionId, data.cwd)}
            className="min-w-0 flex-1 truncate text-left font-mono text-foreground transition-colors hover:text-brand"
          >
            {data.cwd}
          </button>
        </PathRow>

        <PathRow label={t("note.sess_file")} copyValue={data.transcript_path}>
          <span
            className="min-w-0 flex-1 truncate font-mono text-muted-foreground"
            title={data.transcript_path}
          >
            {data.transcript_path}
          </span>
          <span className="shrink-0 rounded bg-accent px-1.5 py-px font-mono text-2xs text-text-tertiary">
            {data.compressed ? t("note.sess_fmt_zst") : t("note.sess_fmt_plain")}
          </span>
          <span className="shrink-0 tabular-nums text-muted-foreground">
            {formatBytes(data.transcript_bytes)}
          </span>
          {stateLabel && <span className="shrink-0 text-warn">· {stateLabel}</span>}
        </PathRow>

        <PathRow label={t("note.sess_sidecar")} copyValue={data.sidecar_dir}>
          <span
            className="min-w-0 flex-1 truncate font-mono text-muted-foreground"
            title={data.sidecar_dir}
          >
            {data.sidecar_dir}
          </span>
        </PathRow>
      </div>

      {/* 活跃命名空间列表：无硬割线、整列文字左缘严格对齐、可打开项行尾悬停显影箭头 */}
      {activeGroups.length > 0 && (
        <div className="space-y-0.5">
          {activeGroups.map((group) => {
            const clickable = Boolean(group.resource_uri);
            const inner = (
              <>
                <span className="min-w-0">
                  <GroupLabel label={group.label} active={clickable} />
                </span>
                <span className="flex shrink-0 items-center gap-2">
                  <SpaceSummary space={group.space} />
                  {anyActiveClickable &&
                    (clickable ? (
                      <ArrowUpRightIcon className="size-3.5 shrink-0 text-brand opacity-0 transition-opacity group-hover/ns:opacity-100 group-focus-visible/ns:opacity-100 pointer-coarse:opacity-100" />
                    ) : (
                      <span aria-hidden="true" className="size-3.5 shrink-0" />
                    ))}
                </span>
              </>
            );

            if (clickable) {
              return (
                <button
                  key={group.path}
                  type="button"
                  title={`${t("note.sess_open_ns", { label: group.label })}\n${group.path}`}
                  onClick={() => revealSessionNamespace(sessionId, group.resource_uri as string)}
                  className="group/ns flex w-full items-center justify-between gap-3 rounded-lg px-2 py-1.5 text-left text-xs transition-colors hover:bg-surface-hover"
                >
                  {inner}
                </button>
              );
            }

            return (
              <div
                key={group.path}
                title={group.path}
                className="flex items-center justify-between gap-3 rounded-lg px-2 py-1.5 text-xs"
              >
                {inner}
              </div>
            );
          })}
        </div>
      )}

      {/* 底部汇总栏：空目录折叠入口 + 子会话/临时缓存统计 */}
      {showFooterBar && (
        <div className="space-y-2 border-t border-border-subtle pt-2 text-2xs text-text-tertiary">
          <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1">
            {emptyGroups.length > 0 ? (
              <button
                type="button"
                aria-expanded={emptyOpen}
                onClick={() => setEmptyOpen((value) => !value)}
                className="inline-flex items-center gap-1 transition-colors hover:text-foreground"
              >
                <ChevronRightIcon
                  className={cn(
                    "size-3 shrink-0 motion-safe:transition-transform",
                    emptyOpen && "rotate-90",
                  )}
                />
                <span>
                  {emptyOpen
                    ? t("note.sess_hide_empty")
                    : `${t("note.sess_empty_dirs", { n: emptyGroups.length })} (${emptyGroups.map((g) => groupHeadName(g.label)).join(" · ")})`}
                </span>
              </button>
            ) : (
              <span />
            )}

            {(showChildren || showCache) && (
              <div
                className="flex flex-wrap items-center gap-x-3 gap-y-1 tabular-nums"
                title={t("note.sess_footer")}
              >
                {showChildren && (
                  <span>
                    {t("note.sess_children")} · {t("note.sess_files", { n: data.children.files })} ·{" "}
                    {formatBytes(data.children.bytes)}
                  </span>
                )}
                {showCache && (
                  <span>
                    {t("note.sess_cache")} · {t("note.sess_files", { n: data.cache.files })} ·{" "}
                    {formatBytes(data.cache.bytes)}
                  </span>
                )}
              </div>
            )}
          </div>

          <FoldPanel open={emptyOpen && emptyGroups.length > 0}>
            <div className="flex flex-wrap gap-1.5">
              {emptyGroups.map((group) =>
                group.resource_uri ? (
                  <button
                    key={group.path}
                    type="button"
                    title={`${t("note.sess_open_ns", { label: group.label })}\n${group.path}`}
                    onClick={() => revealSessionNamespace(sessionId, group.resource_uri as string)}
                    className="inline-flex items-center gap-1 rounded-md bg-accent/60 px-2 py-0.5 text-2xs text-text-tertiary transition-colors hover:bg-accent hover:text-foreground"
                  >
                    <span>{groupHeadName(group.label)}</span>
                    <span className="opacity-65">· 0 B</span>
                  </button>
                ) : (
                  <span
                    key={group.path}
                    title={group.path}
                    className="inline-flex items-center gap-1 rounded-md bg-accent/45 px-2 py-0.5 text-2xs text-text-tertiary/80"
                  >
                    <span>{groupHeadName(group.label)}</span>
                    <span className="opacity-65">· 0 B</span>
                  </span>
                ),
              )}
            </div>
          </FoldPanel>
        </div>
      )}
    </div>
  );
}

// ---------- /compact-skills 进度与结果视图 ----------

function SkillsCompactView({ data }: { data: SkillsCompactNoteData }) {
  const t = useT();
  const warnings = data.result?.warnings ?? [];
  const [warningsOpen, setWarningsOpen] = useState(
    () => warnings.length > 0 && warnings.length <= 3,
  );

  if (data.phase === "error") {
    return (
      <div className="flex items-start gap-2 text-xs text-destructive">
        <CircleXIcon className="mt-0.5 size-3.5 shrink-0" />
        <div className="min-w-0 flex-1 whitespace-pre-wrap break-words">{data.error}</div>
      </div>
    );
  }

  if (data.phase === "done" && data.result) {
    return (
      <div className="space-y-2.5">
        <div className="flex items-start gap-2 text-ui text-foreground">
          <CheckCircle2Icon className="mt-0.5 size-3.5 shrink-0 text-success" />
          <span className="min-w-0 flex-1 break-words">{data.result.message}</span>
        </div>
        {warnings.length > 0 && (
          <div className="rounded-lg bg-code px-3 py-2">
            <button
              type="button"
              aria-expanded={warningsOpen}
              onClick={() => setWarningsOpen((value) => !value)}
              className="flex items-center gap-1.5 text-xs font-medium text-warn transition-colors hover:text-foreground"
            >
              <ChevronRightIcon
                className={cn(
                  "size-3.5 shrink-0 motion-safe:transition-transform duration-180 ease-[var(--ease-out-expo)]",
                  warningsOpen && "rotate-90",
                )}
              />
              <span>{t("note.skills_warnings", { n: warnings.length })}</span>
            </button>
            <FoldPanel open={warningsOpen}>
              <ul className="mt-1.5 ml-1.5 space-y-1 border-l border-border-strong pl-3">
                {warnings.map((warning, index) => (
                  <li
                    // biome-ignore lint/suspicious/noArrayIndexKey: 警告列表为一次性只读结果
                    key={index}
                    className="text-xs leading-relaxed text-muted-foreground break-words"
                  >
                    {warning}
                  </li>
                ))}
              </ul>
            </FoldPanel>
          </div>
        )}
      </div>
    );
  }

  const stageLabel =
    data.phase === "cleaning"
      ? t("skills.cleaning")
      : data.phase === "committing"
        ? t("skills.committing")
        : data.phase === "generating"
          ? t("skills.compacting")
          : t("skills.preparing");
  const progress = data.progress;
  const percent =
    progress && progress.total > 0
      ? Math.min(100, Math.round((progress.completed / progress.total) * 100))
      : null;

  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="text-muted-foreground">{stageLabel}</span>
        {progress && (
          <span className="tabular-nums text-text-tertiary">
            {progress.completed} / {progress.total}
            {progress.skipped > 0 ? ` · ${t("note.skills_skipped", { n: progress.skipped })}` : ""}
          </span>
        )}
      </div>
      <div className="h-1 w-full overflow-hidden rounded-full bg-accent">
        <div
          className={cn(
            "h-full rounded-full bg-brand transition-[width] duration-200",
            percent === null && "w-1/3 motion-safe:animate-pulse",
          )}
          style={percent !== null ? { width: `${percent}%` } : undefined}
        />
      </div>
    </div>
  );
}

// ---------- 上下文压缩居中发丝分隔条 ----------

/** 阶段净变化：减少用 U+2212 减号，与 DiffStat 同符号。 */
function formatTokenDelta(before: number, after: number): string {
  if (after === before) return "0";
  const magnitude = formatTokens(Math.abs(after - before));
  return after < before ? `−${magnitude}` : `+${magnitude}`;
}

export function CompactionDivider({ block }: { block: Extract<Block, { kind: "status" }> }) {
  const t = useT();
  const hasProvider = useHasTooltipProvider();
  const info = block.compaction;
  if (!info) return null;
  const running = info.phase === "running";
  const before = info.tokensBefore;
  const after = info.tokensAfter;
  const hasTokens = !running && before !== undefined && after !== undefined;
  const duration =
    !running && info.durationMs !== undefined ? formatDuration(info.durationMs) : undefined;
  const stages = info.stages ?? [];
  // 仅裁剪历史时显示「已裁剪」；缺少 full 字段的日志默认按「已压缩」处理。
  let label = t("note.compacted");
  if (running) label = t("note.compacting");
  else if (info.full === false) label = t("note.trimmed");
  // 单阶段或旧日志没有阶段链时，浮层给方法、模型、精确 token 与耗时，不重复分隔条上的约数。
  const summary = [
    compactionMethodLabel(info.method, info.full, stages),
    info.full !== false ? info.model : undefined,
    hasTokens ? `${before.toLocaleString()} → ${after.toLocaleString()} tokens` : block.text,
    duration,
  ]
    .filter(Boolean)
    .join(" · ");

  const tooltip = !running && hasProvider;
  const content = (
    <span
      // 全局 :focus-visible 不画外圈：悬停与键盘聚焦都用文字提亮表达可查看明细。
      tabIndex={tooltip ? 0 : undefined}
      className={cn(
        "inline-flex min-w-0 flex-wrap items-center justify-center gap-x-1.5 gap-y-1",
        tooltip &&
          "cursor-default transition-colors hover:text-muted-foreground focus-visible:text-muted-foreground",
      )}
    >
      {running && <Loader2Icon className="size-3 animate-spin" />}
      <span>{label}</span>
      {hasTokens && (
        <span className="whitespace-nowrap tabular-nums">
          · {formatTokens(before)} → {formatTokens(after)} tokens
        </span>
      )}
      {duration && <span className="whitespace-nowrap tabular-nums">· {duration}</span>}
    </span>
  );
  const body = tooltip ? (
    <Tooltip>
      <TooltipTrigger asChild>{content}</TooltipTrigger>
      <TooltipContent side="top">
        {stages.length > 1 ? (
          <div className="space-y-1">
            {info.full !== false && info.model && (
              <div className="font-mono text-2xs text-background/75">{info.model}</div>
            )}
            {/* 同一网格内分列，各行的前后 token 与净变化纵向对齐。 */}
            <div className="grid grid-cols-[repeat(5,auto)] items-baseline gap-x-2 gap-y-0.5 tabular-nums">
              {stages.map((stage, index) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: 阶段链只追加、不重排，方法名不保证唯一
                <Fragment key={index}>
                  <span className="pr-1 text-background/70">{stage.method}</span>
                  <span className="text-right">{formatTokens(stage.tokens_before)}</span>
                  <span className="text-background/50">→</span>
                  <span className="text-right">{formatTokens(stage.tokens_after)}</span>
                  <span className="pl-1 text-right">
                    {formatTokenDelta(stage.tokens_before, stage.tokens_after)}
                  </span>
                </Fragment>
              ))}
            </div>
          </div>
        ) : (
          summary
        )}
      </TooltipContent>
    </Tooltip>
  ) : (
    content
  );

  return (
    <div
      role="status"
      title={tooltip ? undefined : summary}
      className="flex items-center gap-3 py-1 text-xs text-text-tertiary"
    >
      <span aria-hidden="true" className="h-px min-w-4 flex-1 bg-border-subtle" />
      {body}
      <span aria-hidden="true" className="h-px min-w-4 flex-1 bg-border-subtle" />
    </div>
  );
}
