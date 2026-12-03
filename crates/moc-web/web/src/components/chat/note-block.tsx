// 本地命令便签（Note）与上下文压缩分隔条。
// 视觉严格遵循 DESIGN.md：灰底轻卡（bg-code + 发丝轮廓）、无实线高对比描边、
// 水平发丝表、数字 tabular-nums、语义色只标真正有区分度的异常/状态。

import {
  AlertTriangleIcon,
  CheckCircle2Icon,
  CheckIcon,
  ChevronRightIcon,
  CircleXIcon,
  CopyIcon,
  FolderOpenIcon,
  Loader2Icon,
  RefreshCwIcon,
  XIcon,
} from "lucide-react";
import { type ReactNode, useState } from "react";
import { MessageResponse } from "@/components/ai-elements/message";
import { CopyButton } from "@/components/chat/tool-views";
import { IconButton } from "@/components/common/icon-button";
import { PlainLines } from "@/components/common/plain-lines";
import { clockTime, formatBytes, formatTokens, localDateTime } from "@/lib/format";
import { t, useT } from "@/lib/i18n";
import { runInspectionNote } from "@/lib/slash";
import type { Block, NoteBlock, SkillsCompactNoteData } from "@/lib/transcript-model";
import { cn } from "@/lib/utils";
import type {
  SessionDebugInfoResult,
  SessionInspectResult,
  SessionLogState,
  SessionSpaceStats,
  ToolUsageCounts,
} from "@/protocol/types";
import { revealDir, revealSessionNamespace } from "@/store/files";
import { openSession } from "@/store/lifecycle";
import { useTranscript } from "@/store/transcript";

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

function rateTextClass(percent: number | null): string {
  if (percent === null) return "text-text-tertiary";
  if (percent < 80) return "text-destructive";
  if (percent < 95) return "text-warn";
  return "text-foreground";
}

function rateBarClass(percent: number | null): string {
  if (percent === null) return "bg-border-subtle";
  if (percent < 80) return "bg-destructive/80";
  if (percent < 95) return "bg-warn/80";
  return "bg-success/75";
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
      return `${data.id} · ${formatBytes(data.own.bytes)}`;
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
  return (
    <IconButton
      label={t("note.copy")}
      size="xs"
      onClick={(event) => {
        event.stopPropagation();
        void navigator.clipboard.writeText(text);
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1200);
      }}
    >
      {copied ? <CheckIcon className="text-success" /> : <CopyIcon />}
    </IconButton>
  );
}

/** 本地命令便签主容器：独立成块、可折叠、可刷新（只读快照）、可复制、可关闭。 */
export function NoteBlockCard({ sessionId, block }: { sessionId: string; block: NoteBlock }) {
  const t = useT();
  const [open, setOpen] = useState(true);
  const isError = block.tone === "error";
  const label = block.command ?? block.title ?? "Note";
  const summary = !open ? collapsedSummary(block) : undefined;
  const dismiss = () => useTranscript.getState().dismissBlock(sessionId, block.id);
  const refresh = block.refreshable
    ? () => {
        if (block.loading) return;
        void runInspectionNote(sessionId, block.refreshable as "debuginfo" | "session", block.id);
      }
    : undefined;

  return (
    <div
      role="status"
      data-note-command={block.command}
      className="group/note overflow-hidden rounded-xl bg-code ring-1 ring-inset ring-border-subtle"
    >
      <div
        className={cn(
          "flex min-h-9 items-center gap-2 px-3 py-1.5",
          open && "border-b border-border-subtle",
        )}
      >
        <button
          type="button"
          aria-expanded={open}
          title={t("note.local_hint")}
          onClick={() => setOpen((value) => !value)}
          className="flex min-w-0 flex-1 items-center gap-1.5 text-left transition-colors hover:text-foreground"
        >
          <ChevronRightIcon
            className={cn(
              "size-3.5 shrink-0 text-text-tertiary motion-safe:transition-transform",
              open && "rotate-90",
            )}
          />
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
            <span className="shrink-0 text-2xs tabular-nums text-text-tertiary">
              {clockTime(block.atMs)}
            </span>
          )}
        </button>

        <div className="flex shrink-0 items-center gap-0.5 text-text-tertiary">
          {refresh && (
            <IconButton
              label={t("note.refresh")}
              size="xs"
              disabled={block.loading}
              onClick={(event) => {
                event.stopPropagation();
                refresh();
              }}
            >
              <RefreshCwIcon className={cn(block.loading && "animate-spin")} />
            </IconButton>
          )}
          {block.text.trim().length > 0 && <HeaderCopyButton text={block.text} />}
          <IconButton
            label={t("note.dismiss")}
            size="xs"
            onClick={(event) => {
              event.stopPropagation();
              dismiss();
            }}
          >
            <XIcon />
          </IconButton>
        </div>
      </div>

      {open && (
        <div className="px-3.5 py-3">
          <NoteBodyContent sessionId={sessionId} block={block} />
        </div>
      )}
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
        <div className="[--moc-prose-bg:var(--code-bg)] [--moc-prose-color:var(--foreground)] [--moc-prose-size:var(--font-size-ui)]">
          <MessageResponse sessionId={sessionId} mode="static">
            {block.body.text}
          </MessageResponse>
        </div>
      );
    case "plain":
      return (
        <div
          className={cn(
            "text-ui leading-relaxed",
            block.tone === "error" ? "text-destructive" : "text-muted-foreground",
          )}
        >
          <PlainLines text={block.body.text} />
        </div>
      );
    default:
      return (
        <div
          className={cn(
            "text-ui leading-relaxed",
            block.tone === "error" ? "text-destructive" : "text-muted-foreground",
          )}
        >
          <PlainLines text={block.text} />
        </div>
      );
  }
}

// ---------- /debuginfo 结构化表格视图 ----------

function CountCell({
  value,
  tone = "default",
  bold = false,
}: {
  value: number;
  tone?: "default" | "error" | "warn" | "brand";
  bold?: boolean;
}) {
  const zero = value === 0;
  return (
    <td
      className={cn(
        "py-1.5 pl-3 text-right text-xs tabular-nums whitespace-nowrap",
        zero
          ? "text-text-tertiary/60"
          : tone === "error"
            ? "font-medium text-destructive"
            : tone === "warn"
              ? "font-medium text-warn"
              : tone === "brand"
                ? "font-medium text-brand"
                : bold
                  ? "font-medium text-foreground"
                  : "text-muted-foreground",
      )}
    >
      {value.toLocaleString()}
    </td>
  );
}

function SuccessCell({ counts, bold = false }: { counts: ToolUsageCounts; bold?: boolean }) {
  const { label, percent } = successRate(counts);
  return (
    <td className="py-1.5 pl-4 pr-0 text-right whitespace-nowrap">
      <div className="inline-flex items-center justify-end gap-2">
        <span
          className={cn(
            "text-xs tabular-nums",
            bold && percent !== null && percent >= 95 ? "font-medium" : undefined,
            rateTextClass(percent),
          )}
        >
          {label}
        </span>
        <span
          aria-hidden="true"
          className="hidden h-1 w-10 overflow-hidden rounded-full bg-border-subtle sm:inline-block"
        >
          {percent !== null && (
            <span
              className={cn("block h-full rounded-full", rateBarClass(percent))}
              style={{ width: `${Math.min(100, Math.max(0, percent))}%` }}
            />
          )}
        </span>
      </div>
    </td>
  );
}

function DebugInfoView({ data }: { data: SessionDebugInfoResult }) {
  const t = useT();
  const showDenied = data.total.denied > 0;
  const showCancelled = data.total.cancelled > 0;
  const showPending = data.total.pending > 0;

  return (
    <div className="space-y-2.5">
      {data.tools.length === 0 ? (
        <div className="text-xs text-text-tertiary">{t("note.debug_empty")}</div>
      ) : (
        <div className="overflow-x-auto">
          <table className="w-full border-collapse">
            <thead>
              <tr className="border-b border-border-subtle text-2xs font-medium text-text-tertiary">
                <th className="pb-1.5 pl-0 text-left font-medium">{t("note.debug_col_tool")}</th>
                <th className="pb-1.5 pl-3 text-right font-medium">{t("note.debug_col_calls")}</th>
                <th className="pb-1.5 pl-3 text-right font-medium">{t("note.debug_col_ok")}</th>
                <th className="pb-1.5 pl-3 text-right font-medium">{t("note.debug_col_failed")}</th>
                {showDenied && (
                  <th className="pb-1.5 pl-3 text-right font-medium">
                    {t("note.debug_col_denied")}
                  </th>
                )}
                {showCancelled && (
                  <th className="pb-1.5 pl-3 text-right font-medium">
                    {t("note.debug_col_cancelled")}
                  </th>
                )}
                {showPending && (
                  <th className="pb-1.5 pl-3 text-right font-medium">
                    {t("note.debug_col_pending")}
                  </th>
                )}
                <th className="pb-1.5 pr-0 pl-4 text-right font-medium">
                  {t("note.debug_col_success")}
                </th>
              </tr>
            </thead>
            <tbody>
              {data.tools.map((row) => (
                <tr key={row.name} className="border-b border-border-subtle/70">
                  <td className="max-w-48 truncate py-1.5 pl-0 font-mono text-xs text-foreground">
                    <span title={row.name}>{row.name}</span>
                  </td>
                  <CountCell value={row.counts.calls} />
                  <CountCell value={row.counts.completed} />
                  <CountCell value={row.counts.error} tone="error" />
                  {showDenied && <CountCell value={row.counts.denied} tone="warn" />}
                  {showCancelled && <CountCell value={row.counts.cancelled} tone="warn" />}
                  {showPending && <CountCell value={row.counts.pending} tone="brand" />}
                  <SuccessCell counts={row.counts} />
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr className="border-t border-border">
                <td className="pt-2 pb-0.5 pl-0 text-xs font-medium text-foreground">
                  {t("note.debug_total")}
                </td>
                <CountCell value={data.total.calls} bold />
                <CountCell value={data.total.completed} bold />
                <CountCell value={data.total.error} tone="error" bold />
                {showDenied && <CountCell value={data.total.denied} tone="warn" bold />}
                {showCancelled && <CountCell value={data.total.cancelled} tone="warn" bold />}
                {showPending && <CountCell value={data.total.pending} tone="brand" bold />}
                <SuccessCell counts={data.total} bold />
              </tr>
            </tfoot>
          </table>
        </div>
      )}

      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-subtle pt-2 text-2xs text-text-tertiary">
        <span className="tabular-nums">{t("note.debug_compactions", { n: data.compactions })}</span>
        {data.tools.length > 0 && (
          <span className="tabular-nums">
            {t("note.debug_tools_count", { n: data.tools.length })}
          </span>
        )}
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
    <span className="inline-flex items-baseline gap-1.5 tabular-nums">
      <span className="text-text-tertiary">{t("note.sess_files", { n: space.files })}</span>
      <span className="text-text-tertiary/60">·</span>
      <span className={space.bytes > 0 ? "text-foreground" : "text-text-tertiary"}>
        {formatBytes(space.bytes)}
      </span>
      {space.incomplete && <span className="text-warn">({t("note.sess_incomplete")})</span>}
    </span>
  );
}

function MetaRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <>
      <dt className="py-0.5 text-xs whitespace-nowrap text-text-tertiary">{label}</dt>
      <dd className="flex min-w-0 items-center gap-1.5 py-0.5 text-xs text-foreground">
        {children}
      </dd>
    </>
  );
}

/** 将 `Plans · local://` 拆为主标签与等宽 URI 后缀，保持服务端本地化文案同时拉开视觉层次。 */
function GroupLabel({ label }: { label: string }) {
  const sep = label.indexOf(" · ");
  if (sep < 0) return <span className="truncate">{label}</span>;
  const head = label.slice(0, sep);
  const uri = label.slice(sep + 3);
  return (
    <span className="inline-flex min-w-0 items-baseline gap-1.5">
      <span className="truncate">{head}</span>
      <span className="truncate font-mono text-2xs text-text-tertiary">{uri}</span>
    </span>
  );
}

function SessionInspectView({
  sessionId,
  data,
}: {
  sessionId: string;
  data: SessionInspectResult;
}) {
  const t = useT();
  const stateLabel = logStateText(data.transcript_state);
  const showChildren = data.children.files > 0 || data.children.incomplete;
  const showCache = data.cache.files > 0 || data.cache.incomplete;

  return (
    <div className="space-y-3">
      <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-0.5">
        <MetaRow label={t("note.sess_id")}>
          <span className="truncate font-mono text-foreground" title={data.id}>
            {data.id}
          </span>
          <CopyButton text={data.id} />
        </MetaRow>
        <MetaRow label={t("note.sess_title")}>
          <span className="truncate text-foreground" title={data.title}>
            {data.title}
          </span>
        </MetaRow>
        <MetaRow label={t("note.sess_cwd")}>
          <button
            type="button"
            title={`${data.cwd} · ${t("note.sess_open_dir")}`}
            onClick={() => revealDir(sessionId, data.cwd)}
            className="min-w-0 truncate text-left font-mono text-muted-foreground transition-colors hover:text-brand"
          >
            {data.cwd}
          </button>
          <CopyButton text={data.cwd} />
        </MetaRow>
        <MetaRow label={t("note.sess_created")}>
          <span
            className="tabular-nums text-muted-foreground"
            title={new Date(data.created_at_ms).toISOString()}
          >
            {localDateTime(data.created_at_ms)}
          </span>
        </MetaRow>
        <MetaRow label={t("note.sess_updated")}>
          <span
            className="tabular-nums text-muted-foreground"
            title={new Date(data.updated_at_ms).toISOString()}
          >
            {localDateTime(data.updated_at_ms)}
          </span>
        </MetaRow>
        {data.parent_session_id && (
          <MetaRow label={t("note.sess_parent")}>
            <button
              type="button"
              title={t("note.sess_open_session", { id: data.parent_session_id })}
              onClick={() => void openSession(data.parent_session_id as string)}
              className="truncate font-mono text-brand hover:underline"
            >
              {data.parent_session_id}
            </button>
          </MetaRow>
        )}
        {data.forked_from && (
          <MetaRow label={t("note.sess_forked")}>
            <button
              type="button"
              title={t("note.sess_open_session", { id: data.forked_from })}
              onClick={() => void openSession(data.forked_from as string)}
              className="truncate font-mono text-brand hover:underline"
            >
              {data.forked_from}
            </button>
          </MetaRow>
        )}
      </dl>

      <div className="space-y-2 border-t border-border-subtle pt-2.5">
        <div className="space-y-0.5">
          <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
            <div className="flex items-center gap-2">
              <span className="font-medium text-foreground">{t("note.sess_file")}</span>
              <span className="rounded bg-accent px-1.5 py-px font-mono text-2xs text-muted-foreground">
                {data.compressed ? t("note.sess_fmt_zst") : t("note.sess_fmt_plain")}
              </span>
            </div>
            <div className="flex items-center gap-1.5 tabular-nums">
              <span className="text-foreground">{formatBytes(data.transcript_bytes)}</span>
              {stateLabel && <span className="text-warn">· {stateLabel}</span>}
            </div>
          </div>
          <div className="flex items-center gap-1">
            <span
              className="min-w-0 flex-1 truncate font-mono text-2xs text-text-tertiary"
              title={data.transcript_path}
            >
              {data.transcript_path}
            </span>
            <CopyButton text={data.transcript_path} />
          </div>
        </div>

        <div className="flex items-center gap-2 text-2xs">
          <span className="shrink-0 text-text-tertiary">{t("note.sess_sidecar")}</span>
          <span
            className="min-w-0 flex-1 truncate font-mono text-text-tertiary"
            title={data.sidecar_dir}
          >
            {data.sidecar_dir}
          </span>
          <CopyButton text={data.sidecar_dir} />
        </div>

        <div className="divide-y divide-border-subtle/70 border-t border-border-subtle/70">
          {data.groups.map((group) => (
            <div
              key={group.path}
              title={group.path}
              className="flex items-center justify-between gap-3 py-1.5 text-xs"
            >
              {group.resource_uri ? (
                <button
                  type="button"
                  title={`${t("note.sess_open_ns", { label: group.label })}\n${group.path}`}
                  onClick={() => revealSessionNamespace(sessionId, group.resource_uri as string)}
                  className="inline-flex min-w-0 items-center gap-1.5 text-left text-foreground transition-colors hover:text-brand"
                >
                  <FolderOpenIcon className="size-3 shrink-0 text-text-tertiary" />
                  <GroupLabel label={group.label} />
                </button>
              ) : (
                <span className="min-w-0 text-muted-foreground">
                  <GroupLabel label={group.label} />
                </span>
              )}
              <div className="shrink-0">
                <SpaceSummary space={group.space} />
              </div>
            </div>
          ))}
        </div>

        <div className="space-y-1 border-t border-border-subtle pt-2 text-2xs">
          <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
            <div className="flex items-baseline gap-1.5">
              <span className="text-text-tertiary">{t("note.sess_own")}</span>
              <SpaceSummary space={data.own} />
            </div>
            {showChildren && (
              <div className="flex items-baseline gap-1.5">
                <span className="text-text-tertiary">{t("note.sess_children")}</span>
                <SpaceSummary space={data.children} />
              </div>
            )}
            {showCache && (
              <div className="flex items-baseline gap-1.5">
                <span className="text-text-tertiary">{t("note.sess_cache")}</span>
                <SpaceSummary space={data.cache} />
              </div>
            )}
          </div>
          <div className="text-text-tertiary/80">{t("note.sess_footer")}</div>
        </div>
      </div>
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
      <div className="space-y-2">
        <div className="flex items-start gap-2 text-ui text-foreground">
          <CheckCircle2Icon className="mt-0.5 size-3.5 shrink-0 text-success" />
          <span className="min-w-0 flex-1 break-words">{data.result.message}</span>
        </div>
        {warnings.length > 0 && (
          <div className="border-t border-border-subtle pt-2">
            <button
              type="button"
              aria-expanded={warningsOpen}
              onClick={() => setWarningsOpen((value) => !value)}
              className="flex items-center gap-1.5 text-xs text-warn transition-colors hover:text-foreground"
            >
              <ChevronRightIcon
                className={cn(
                  "size-3.5 shrink-0 motion-safe:transition-transform",
                  warningsOpen && "rotate-90",
                )}
              />
              <span>{t("note.skills_warnings", { n: warnings.length })}</span>
            </button>
            {warningsOpen && (
              <ul className="mt-1.5 space-y-1 pl-5">
                {warnings.map((warning, index) => (
                  <li
                    // biome-ignore lint/suspicious/noArrayIndexKey: 警告列表为一次性只读结果
                    key={index}
                    className="flex items-start gap-1.5 text-xs text-muted-foreground"
                  >
                    <AlertTriangleIcon className="mt-0.5 size-3 shrink-0 text-warn" />
                    <span className="min-w-0 flex-1 break-words">{warning}</span>
                  </li>
                ))}
              </ul>
            )}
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
      <div className="h-1 w-full overflow-hidden rounded-full bg-border-subtle">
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

export function CompactionDivider({ block }: { block: Extract<Block, { kind: "status" }> }) {
  const t = useT();
  const info = block.compaction;
  if (!info) return null;
  const running = info.phase === "running";
  const hasTokens = !running && info.tokensBefore !== undefined && info.tokensAfter !== undefined;
  const tooltip = hasTokens
    ? `${info.method ? `${info.method} · ` : ""}${info.tokensBefore?.toLocaleString()} → ${info.tokensAfter?.toLocaleString()} tokens`
    : block.text;

  return (
    <div
      role="status"
      title={tooltip}
      className="flex items-center gap-3 py-1 text-xs text-text-tertiary"
    >
      <span aria-hidden="true" className="h-px flex-1 bg-border-subtle" />
      <span className="inline-flex shrink-0 items-center gap-1.5">
        {running && <Loader2Icon className="size-3 animate-spin" />}
        <span>{running ? t("note.compacting") : t("note.compacted")}</span>
        {hasTokens && (
          <span className="tabular-nums">
            · {formatTokens(info.tokensBefore as number)} →{" "}
            {formatTokens(info.tokensAfter as number)}
          </span>
        )}
      </span>
      <span aria-hidden="true" className="h-px flex-1 bg-border-subtle" />
    </div>
  );
}
