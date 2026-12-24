// Overview 子区块与共享诊断原语：
// - 结构化报错解析与范围重叠告警（Overview / Members 复用）
// - moc 原生柔灰无框内嵌卡（bg-code）：Goal、Running、可折叠 Done 进度卡、单列 Threads 与底部 Team 筛选条。

import {
  AlertCircleIcon,
  CheckCircle2Icon,
  ChevronRightIcon,
  CircleDashedIcon,
  Loader2Icon,
} from "lucide-react";
import { memo, useState } from "react";
import { Shimmer } from "@/components/ai-elements/shimmer";
import { FoldPanel } from "@/components/common/motion";
import { DiffStat, relativeToCwd } from "@/components/panels/diff-file";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmMember } from "@/protocol/types";
import { navigateToSubagent } from "@/store/panel-actions";
import { BeeChip, BeeTile, MiniSwarmTile, memberBeePose } from "./bees";
import { type MemberState, memberState } from "./data";
import {
  CollapsibleProse,
  cleanPostSnippet,
  memberTaskTitle,
  stripLeadingMentions,
} from "./post-body";

export type RecordedFileChange = {
  path: string;
  added: number;
  removed: number;
  partial: boolean;
};

export type ParsedReason = {
  headline: string;
  details: Array<{ key: string; label?: string; value: string }>;
  changes: RecordedFileChange[];
};

const CHANGES_MARKER = "Recorded file changes:";
const CHANGE_LINE_RE = /^(.*)\s+\+(\d+),-(\d+)(\s+\(partial diff\))?$/;
const DETAIL_FIELD_RE = /^([\p{L}A-Za-z0-9 _/-]{1,24})[：:]\s+(.+)$/u;

/**
 * 将子代理原始报错拆解为简洁首行摘要、结构化诊断字段和相对路径变更清单，
 * 避免原始多行日志被折叠成冗长文本墙、重复上游消息或暴露宿主机绝对路径。
 */
export function parseMemberReason(raw: string, cwd?: string): ParsedReason {
  const trimmed = raw.trim();
  if (!trimmed) return { headline: "", details: [], changes: [] };

  const markerIdx = trimmed.indexOf(CHANGES_MARKER);
  const errorPart = (markerIdx >= 0 ? trimmed.slice(0, markerIdx) : trimmed).trim();
  const changesPart = markerIdx >= 0 ? trimmed.slice(markerIdx + CHANGES_MARKER.length).trim() : "";

  const changes: RecordedFileChange[] = [];
  if (changesPart) {
    for (const line of changesPart.split(/\r?\n/)) {
      const clean = line.trim();
      if (!clean) continue;
      const m = clean.match(CHANGE_LINE_RE);
      if (m) {
        changes.push({
          path: relativeToCwd(m[1].trim(), cwd),
          added: Number(m[2]),
          removed: Number(m[3]),
          partial: Boolean(m[4]),
        });
      }
    }
  }

  const lines = errorPart
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);

  if (!lines.length) {
    return { headline: trimmed, details: [], changes };
  }

  let headline = lines[0];
  const details: Array<{ key: string; label?: string; value: string }> = [];
  let hasUpstreamDetail = false;
  let detailSeq = 0;

  for (const line of lines.slice(1)) {
    const field = line.match(DETAIL_FIELD_RE);
    const key = `d-${detailSeq++}`;
    if (field) {
      const label = field[1].trim();
      const value = field[2].trim();
      if (label === "上游消息" || label.toLowerCase() === "upstream") {
        hasUpstreamDetail = true;
      }
      details.push({ key, label, value });
    } else {
      details.push({ key, value: line });
    }
  }

  // 当下方诊断字段已包含完整上游消息时，裁去首行尾部重复截断的上游片段，避免同一条报错连印两遍。
  if (hasUpstreamDetail) {
    const parts = headline.split(" · ");
    if (parts.length >= 3) {
      const last = parts[parts.length - 1];
      if (last.includes("Upstream") || last.endsWith("…") || last.endsWith("...")) {
        headline = parts.slice(0, -1).join(" · ");
      }
    }
  }

  return { headline, details, changes };
}

export function MemberReasonBlock({
  reason,
  cwd,
  tone = "warn",
  defaultOpen = false,
}: {
  reason: string;
  cwd?: string;
  tone?: "warn" | "destructive";
  defaultOpen?: boolean;
}) {
  const t = useT();
  const [open, setOpen] = useState(defaultOpen);
  const parsed = parseMemberReason(reason, cwd);
  const hasMore = parsed.details.length > 0 || parsed.changes.length > 0;

  return (
    <div className="flex min-w-0 flex-col gap-1.5 text-xs">
      <div className="flex flex-wrap items-baseline gap-x-2 gap-y-1">
        <p
          className={cn(
            "min-w-0 flex-1 leading-relaxed [overflow-wrap:anywhere]",
            tone === "destructive" ? "text-destructive" : "text-foreground",
          )}
        >
          {parsed.headline}
        </p>
        {hasMore && (
          <button
            type="button"
            aria-expanded={open}
            onClick={(e) => {
              e.stopPropagation();
              setOpen((v) => !v);
            }}
            className="inline-flex shrink-0 items-center gap-0.5 text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
          >
            <ChevronRightIcon
              className={cn("size-3 transition-transform duration-150", open && "rotate-90")}
            />
            <span>{t(open ? "sw.hide_details" : "sw.details")}</span>
          </button>
        )}
      </div>

      {hasMore && (
        <FoldPanel open={open}>
          <div className="flex flex-col gap-2 rounded-lg bg-background/70 p-2.5">
            {parsed.details.length > 0 && (
              <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-xs leading-relaxed">
                {parsed.details.map((item) =>
                  item.label ? (
                    <div key={item.key} className="contents">
                      <dt className="shrink-0 text-text-tertiary">{item.label}</dt>
                      <dd className="min-w-0 text-muted-foreground [overflow-wrap:anywhere]">
                        {item.value}
                      </dd>
                    </div>
                  ) : (
                    <p
                      key={item.key}
                      className="col-span-2 text-muted-foreground [overflow-wrap:anywhere]"
                    >
                      {item.value}
                    </p>
                  ),
                )}
              </dl>
            )}

            {parsed.changes.length > 0 && (
              <div className="flex flex-col gap-1 border-t border-border-subtle pt-2">
                <span className="text-2xs font-medium text-text-tertiary">
                  {t("sw.recorded_changes")}
                </span>
                <ul className="flex flex-col gap-0.5">
                  {parsed.changes.map((file) => (
                    <li
                      key={file.path}
                      className="flex items-center justify-between gap-2 font-mono text-2xs"
                    >
                      <span className="min-w-0 truncate text-foreground" title={file.path}>
                        {file.path}
                      </span>
                      <DiffStat added={file.added} removed={file.removed} />
                    </li>
                  ))}
                </ul>
              </div>
            )}
          </div>
        </FoldPanel>
      )}
    </div>
  );
}

type OverlapGroup = {
  key: string;
  left?: string;
  right?: string;
  paths: string[];
  raw?: string;
};

const OVERLAP_RE = /^([^\s:↔]+)\s*↔\s*([^\s:↔]+):\s*(.+)$/;

export function groupOverlapWarnings(warnings: readonly string[]): OverlapGroup[] {
  const map = new Map<string, OverlapGroup>();
  const out: OverlapGroup[] = [];
  for (const w of warnings) {
    const match = w.match(OVERLAP_RE);
    if (!match) {
      out.push({ key: w, paths: [], raw: w });
      continue;
    }
    const [, left, right, path] = match;
    const key = `${left}↔${right}`;
    let group = map.get(key);
    if (!group) {
      group = { key, left, right, paths: [] };
      map.set(key, group);
      out.push(group);
    }
    if (!group.paths.includes(path)) {
      group.paths.push(path);
    }
  }
  return out;
}

export function OverlapWarningsAlert({
  warnings,
  members,
}: {
  warnings: readonly string[];
  members: readonly SwarmMember[];
}) {
  const t = useT();
  if (!warnings.length) return null;

  const byName = new Map(members.map((m) => [m.name, m]));
  const groups = groupOverlapWarnings(warnings);
  const involvesSuspended = groups.some(
    (g) => (g.left && byName.get(g.left)?.suspended) || (g.right && byName.get(g.right)?.suspended),
  );

  return (
    <Alert variant="warning">
      <AlertTitle>{t("sw.overlap")}</AlertTitle>
      <AlertDescription className="flex w-full flex-col gap-2">
        <div className="flex flex-col gap-1.5">
          {groups.map((g) =>
            g.raw ? (
              <p key={g.key} className="text-xs leading-relaxed">
                {g.raw}
              </p>
            ) : (
              <div key={g.key} className="flex flex-wrap items-center gap-1.5 text-xs">
                <span className="inline-flex shrink-0 items-center gap-1 font-medium whitespace-nowrap text-foreground">
                  <span>@{g.left}</span>
                  {g.left && byName.get(g.left)?.suspended && (
                    <span className="rounded bg-warn/15 px-1 py-px text-2xs font-normal text-warn">
                      {t("sw.interrupted")}
                    </span>
                  )}
                  <span className="text-text-tertiary">↔</span>
                  <span>@{g.right}</span>
                  {g.right && byName.get(g.right)?.suspended && (
                    <span className="rounded bg-warn/15 px-1 py-px text-2xs font-normal text-warn">
                      {t("sw.interrupted")}
                    </span>
                  )}
                </span>
                <div className="flex flex-wrap items-center gap-1">
                  {g.paths.map((path) => (
                    <code
                      key={path}
                      className="rounded bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground"
                    >
                      {path}
                    </code>
                  ))}
                </div>
              </div>
            ),
          )}
        </div>
        {involvesSuspended && (
          <p className="text-2xs text-muted-foreground">{t("sw.inactive_overlap")}</p>
        )}
      </AlertDescription>
    </Alert>
  );
}

type EvidenceTag = "done" | "review" | "risk" | "blocked" | "user" | "stall";

export type ParsedEvidence = {
  author: string | null;
  tag: EvidenceTag | null;
  body: string;
};

const AUTHOR_PREFIX_RE = /^([A-Za-z0-9_-]+):\s*([\s\S]*)$/;
const TAG_PREFIX_RE = /^\[(done|review|risk|blocked|user|stall)\]\s*([\s\S]*)$/;

export function parseEvidence(text: string): ParsedEvidence {
  let author: string | null = null;
  let rest = text.trim();
  const authorMatch = rest.match(AUTHOR_PREFIX_RE);
  if (authorMatch) {
    author = authorMatch[1];
    rest = authorMatch[2].trim();
  }
  const stripped = stripLeadingMentions(rest);
  const tagMatch = stripped.match(TAG_PREFIX_RE);
  if (tagMatch) {
    const body = stripLeadingMentions(tagMatch[2].trim());
    return {
      author,
      tag: tagMatch[1] as EvidenceTag,
      body: body || tagMatch[2].trim(),
    };
  }
  return { author, tag: null, body: stripped || rest };
}

// ---------- 任务状态原语 ----------

type TaskVisual = "working" | "done" | "blocked" | "queued";

export function taskVisualOf(st: MemberState): TaskVisual {
  if (st === "done") return "done";
  if (st === "interrupted" || st === "user" || st === "stopped") return "blocked";
  if (st === "working") return "working";
  return "queued";
}

export function TaskStateIcon({ kind }: { kind: TaskVisual }) {
  if (kind === "done") {
    return <CheckCircle2Icon aria-hidden="true" className="size-3.5 shrink-0 text-success" />;
  }
  if (kind === "working") {
    return (
      <Loader2Icon
        aria-hidden="true"
        className="size-3.5 shrink-0 text-brand motion-safe:animate-spin"
      />
    );
  }
  if (kind === "blocked") {
    return <AlertCircleIcon aria-hidden="true" className="size-3.5 shrink-0 text-warn" />;
  }
  return (
    <CircleDashedIcon aria-hidden="true" className="size-3.5 shrink-0 text-text-tertiary/70" />
  );
}

export function ProgressRing({
  done,
  running,
  blocked,
  total,
}: {
  done: number;
  running: number;
  blocked: number;
  total: number;
}) {
  if (total > 0 && done >= total) {
    return <CheckCircle2Icon aria-hidden="true" className="size-4 shrink-0 text-success" />;
  }
  const denom = Math.max(1, total);
  const circumference = 2 * Math.PI * 6.5;
  const segs: { key: string; count: number; stroke: string }[] = [
    { key: "done", count: done, stroke: "var(--success)" },
    { key: "running", count: running, stroke: "var(--brand)" },
    { key: "blocked", count: blocked, stroke: "var(--warn)" },
  ];
  let offset = 0;
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 16 16"
      aria-hidden="true"
      className="shrink-0 -rotate-90"
    >
      <circle cx="8" cy="8" r="6.5" fill="none" stroke="var(--border-strong)" strokeWidth="2" />
      {segs.map((seg) => {
        if (!seg.count) return null;
        const len = (seg.count / denom) * circumference;
        const el = (
          <circle
            key={seg.key}
            cx="8"
            cy="8"
            r="6.5"
            fill="none"
            stroke={seg.stroke}
            strokeWidth="2"
            strokeDasharray={`${len.toFixed(2)} ${circumference.toFixed(2)}`}
            strokeDashoffset={(-offset).toFixed(2)}
          />
        );
        offset += len;
        return el;
      })}
    </svg>
  );
}

export function MiniProgressBar({
  done,
  running,
  blocked,
  queued,
}: {
  done: number;
  running: number;
  blocked: number;
  queued: number;
}) {
  return (
    <span
      aria-hidden="true"
      className="inline-flex h-1 w-7 shrink-0 gap-px overflow-hidden rounded-full bg-accent"
    >
      {done > 0 && <span className="bg-success" style={{ flex: done }} />}
      {running > 0 && <span className="bg-brand" style={{ flex: running }} />}
      {blocked > 0 && <span className="bg-warn" style={{ flex: blocked }} />}
      {queued > 0 && <span className="bg-foreground/15" style={{ flex: queued }} />}
    </span>
  );
}

/** 成员当前一句话动态：优先实时活动，其次中断摘要，再次最新发帖（剥离 @点名 与标签噪音）。 */
export function memberLiveNote(m: SwarmMember, cwd?: string): string {
  if (m.status === "working" && !m.suspended && m.activity) return m.activity;
  if (m.suspended && m.reason) return parseMemberReason(m.reason, cwd).headline;
  if (m.reason && m.reason !== "waiting_for_user") return parseMemberReason(m.reason, cwd).headline;
  if (m.last_post?.text) return cleanPostSnippet(m.last_post.text, 160);
  return "";
}

// ---------- Overview 四张核心卡片 ----------

export const GoalCard = memo(function GoalCard({
  title: rawTitle,
  goal,
  goalSummary,
  jump,
}: {
  title: string;
  goal: string;
  goalSummary?: string | null;
  jump: (seq: number) => void;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const [collapsible, setCollapsible] = useState(false);
  const title = rawTitle.trim();
  const summary = goalSummary?.trim();
  const rawGoal = goal.trim();
  // 若目标本身简短（单行 ≤80 字）且已配副标题，直接作为 Goal 主标题；避免与顶栏标题完全重复。
  const shortRawGoal = Boolean(rawGoal && !rawGoal.includes("\n") && rawGoal.length <= 80);
  const headline = summary && shortRawGoal ? rawGoal : title || rawGoal;
  const showRawGoal = Boolean(!summary && rawGoal && rawGoal !== headline);

  return (
    <section className="rounded-xl bg-code px-4 py-3.5">
      <div className="flex items-center justify-between gap-2">
        <span className="text-2xs font-medium text-text-tertiary">{t("sw.goal")}</span>
        {showRawGoal && collapsible && (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
            className="text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
          >
            {t(expanded ? "sw.shorten" : "sw.expand")}
          </button>
        )}
      </div>

      {headline && (
        <h3 className="mt-1 text-title font-medium leading-snug text-foreground">{headline}</h3>
      )}

      {summary ? (
        <p className="mt-1 text-ui leading-relaxed text-muted-foreground">{summary}</p>
      ) : showRawGoal ? (
        <div className="mt-1">
          <CollapsibleProse
            text={rawGoal}
            jump={jump}
            maxHeightClass="max-h-14"
            maxLines={2}
            charBudget={150}
            expanded={expanded}
            onExpandedChange={setExpanded}
            onCollapsibleChange={setCollapsible}
            hideToggle
            className="text-ui leading-relaxed text-muted-foreground"
          />
        </div>
      ) : null}
    </section>
  );
});

export function RunningCard({
  members,
  rootId,
  cwd,
}: {
  members: SwarmMember[];
  rootId: string;
  cwd?: string;
}) {
  const t = useT();
  if (!members.length) return null;

  return (
    <section aria-label={t("sw.running")} className="rounded-xl bg-code px-4 py-3">
      <div className="flex items-center gap-2">
        <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-brand" />
        <h3 className="text-xs font-medium text-foreground">{t("sw.running")}</h3>
        <span className="font-mono text-2xs tabular-nums text-text-tertiary">{members.length}</span>
      </div>

      <ul className="mt-2 divide-y divide-border-subtle">
        {members.map((m) => {
          const st = memberState(m);
          const visual = taskVisualOf(st);
          const title = memberTaskTitle(m) || `@${m.name}`;
          const note = memberLiveNote(m, cwd);
          const working = st === "working";
          const warn = st === "interrupted" || st === "user";
          const rowInner = (
            <>
              <span className="mt-[3px] shrink-0">
                <TaskStateIcon kind={visual} />
              </span>
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
                    {title}
                  </span>
                  <BeeChip name={m.name} pose={memberBeePose(m)} />
                </div>
                {note &&
                  (working ? (
                    <p className="mt-0.5 truncate text-xs" title={note}>
                      <Shimmer as="span">{note}</Shimmer>
                    </p>
                  ) : (
                    <p
                      title={note}
                      className={cn(
                        "mt-0.5 truncate text-xs",
                        warn ? "text-warn" : "text-muted-foreground",
                      )}
                    >
                      {note}
                    </p>
                  ))}
              </div>
            </>
          );

          return (
            <li key={m.name} className="py-1.5 first:pt-1.5 last:pb-0">
              {m.session_id ? (
                <button
                  type="button"
                  onClick={() => m.session_id && navigateToSubagent(rootId, m.session_id)}
                  className="-mx-2 flex w-[calc(100%+1rem)] items-start gap-2.5 rounded-lg px-2 py-1 text-left transition-colors hover:bg-surface-hover"
                >
                  {rowInner}
                </button>
              ) : (
                <div className="flex items-start gap-2.5 py-1">{rowInner}</div>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

export function ProgressCard({
  doneMembers,
  queuedMembers,
  runningCount,
  blockedCount,
  totalCount,
  openThreads,
  rootId,
}: {
  doneMembers: SwarmMember[];
  queuedMembers: SwarmMember[];
  runningCount: number;
  blockedCount: number;
  totalCount: number;
  openThreads: number;
  rootId: string;
}) {
  const t = useT();
  const [open, setOpen] = useState(doneMembers.length > 0 && doneMembers.length <= 3);

  return (
    <section className="overflow-hidden rounded-xl bg-code">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
        className="flex w-full items-center gap-2.5 px-4 py-3 text-left transition-colors hover:bg-surface-hover"
      >
        <ProgressRing
          done={doneMembers.length}
          running={runningCount}
          blocked={blockedCount}
          total={totalCount}
        />
        <span className="text-ui tabular-nums text-muted-foreground">
          <strong className="font-medium text-foreground">
            {doneMembers.length} of {totalCount}
          </strong>{" "}
          tasks done
        </span>
        <span className="ml-auto flex flex-wrap items-center justify-end gap-x-2.5 gap-y-0.5 text-xs tabular-nums text-muted-foreground">
          {blockedCount > 0 && (
            <span className="inline-flex items-center gap-1.5 font-medium text-warn">
              <span aria-hidden="true" className="size-1.5 rounded-full bg-warn" />
              {t("sw.interruptions", { n: blockedCount })}
            </span>
          )}
          {openThreads > 0 && (
            <span>
              {openThreads === 1 ? t("sw.thread_open") : t("sw.threads_open", { n: openThreads })}
            </span>
          )}
          <ChevronRightIcon
            className={cn(
              "size-3.5 text-text-tertiary transition-transform duration-150",
              open ? "-rotate-90" : "rotate-90",
            )}
          />
        </span>
      </button>

      <FoldPanel open={open}>
        <div className="border-t border-border-subtle px-4 py-2">
          {doneMembers.length > 0 ? (
            <ul className="divide-y divide-border-subtle">
              {doneMembers.map((m) => {
                const title = memberTaskTitle(m) || `@${m.name}`;
                const sub = m.last_post?.text ? cleanPostSnippet(m.last_post.text, 160) : "";
                const inner = (
                  <>
                    <TaskStateIcon kind="done" />
                    <div className="min-w-0 flex-1">
                      <div className="line-clamp-2 text-ui font-medium text-foreground">
                        {title}
                      </div>
                      {sub && <div className="truncate text-xs text-muted-foreground">{sub}</div>}
                    </div>
                    <BeeChip name={m.name} pose={memberBeePose(m)} />
                  </>
                );
                return (
                  <li key={m.name} className="py-1.5 first:pt-1 last:pb-1">
                    {m.session_id ? (
                      <button
                        type="button"
                        onClick={() => m.session_id && navigateToSubagent(rootId, m.session_id)}
                        className="-mx-2 flex w-[calc(100%+1rem)] items-center gap-2.5 rounded-lg px-2 py-1 text-left transition-colors hover:bg-surface-hover"
                      >
                        {inner}
                      </button>
                    ) : (
                      <div className="flex items-center gap-2.5 py-1">{inner}</div>
                    )}
                  </li>
                );
              })}
            </ul>
          ) : (
            <p className="py-2 text-xs text-muted-foreground">{t("sw.no_tasks_done")}</p>
          )}

          {queuedMembers.length > 0 && (
            <div className="mt-2 border-t border-border-subtle pt-2">
              <div className="mb-1 text-2xs font-medium text-text-tertiary">
                {t("sw.up_next")} · {queuedMembers.length}
              </div>
              <ul className="divide-y divide-border-subtle">
                {queuedMembers.map((m) => {
                  const title = memberTaskTitle(m) || `@${m.name}`;
                  return (
                    <li key={m.name} className="flex items-center gap-2.5 py-1.5">
                      <TaskStateIcon kind="queued" />
                      <span className="min-w-0 flex-1 truncate text-ui text-muted-foreground">
                        {title}
                      </span>
                      <BeeChip name={m.name} pose={memberBeePose(m)} />
                    </li>
                  );
                })}
              </ul>
            </div>
          )}
        </div>
      </FoldPanel>
    </section>
  );
}

export type ThreadGroup = {
  name: string;
  summary?: string;
  list: SwarmMember[];
  doneCount: number;
  workingCount: number;
  warnCount: number;
  stoppedCount: number;
  queuedCount: number;
  state: "warn" | "moving" | "queued" | "done";
};

const MEMBER_VISUAL_PRIORITY: Record<TaskVisual, number> = {
  blocked: 0,
  working: 1,
  queued: 2,
  done: 3,
};

export function buildThreads(
  workers: SwarmMember[],
  fallbackGroup: string,
  groupSummaries?: Record<string, string> | null,
): ThreadGroup[] {
  const map = new Map<string, SwarmMember[]>();
  for (const m of workers) {
    const key = m.group || fallbackGroup;
    const list = map.get(key) ?? [];
    list.push(m);
    map.set(key, list);
  }
  const priority: Record<ThreadGroup["state"], number> = {
    warn: 0,
    moving: 1,
    queued: 2,
    done: 3,
  };
  return Array.from(map, ([name, rawList]) => {
    const list = [...rawList].sort(
      (a, b) =>
        MEMBER_VISUAL_PRIORITY[taskVisualOf(memberState(a))] -
        MEMBER_VISUAL_PRIORITY[taskVisualOf(memberState(b))],
    );
    let doneCount = 0;
    let workingCount = 0;
    let warnCount = 0;
    let stoppedCount = 0;
    let queuedCount = 0;
    for (const m of list) {
      const st = memberState(m);
      const visual = taskVisualOf(st);
      if (visual === "done") doneCount++;
      else if (visual === "working") workingCount++;
      else if (visual === "blocked") {
        warnCount++;
        if (st === "stopped") stoppedCount++;
      } else queuedCount++;
    }
    const state: ThreadGroup["state"] =
      warnCount > 0
        ? "warn"
        : workingCount > 0
          ? "moving"
          : doneCount === list.length && list.length > 0
            ? "done"
            : doneCount > 0
              ? "moving"
              : "queued";
    const summary = groupSummaries?.[name]?.trim() || undefined;
    return {
      name,
      summary,
      list,
      doneCount,
      workingCount,
      warnCount,
      stoppedCount,
      queuedCount,
      state,
    };
  }).sort((a, b) => priority[a.state] - priority[b.state]);
}

function ThreadMemberRow({ member, rootId }: { member: SwarmMember; rootId: string }) {
  const st = memberState(member);
  const visual = taskVisualOf(st);
  const title = memberTaskTitle(member) || `@${member.name}`;
  return (
    <li className="flex items-center gap-2 text-ui">
      <TaskStateIcon kind={visual} />
      <span
        title={title}
        className={cn(
          "min-w-0 flex-1 truncate",
          visual === "done"
            ? "text-muted-foreground"
            : visual === "blocked"
              ? "text-warn"
              : "text-foreground",
        )}
      >
        {title}
      </span>
      {member.session_id ? (
        <button
          type="button"
          onClick={() => member.session_id && navigateToSubagent(rootId, member.session_id)}
          className="shrink-0 rounded-full transition-opacity hover:opacity-80"
        >
          <BeeChip name={member.name} pose={memberBeePose(member)} />
        </button>
      ) : (
        <BeeChip name={member.name} pose={memberBeePose(member)} />
      )}
    </li>
  );
}

export function ThreadCard({
  thread,
  rootId,
  cwd,
  defaultOpen = false,
}: {
  thread: ThreadGroup;
  rootId: string;
  cwd?: string;
  defaultOpen?: boolean;
}) {
  const t = useT();
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const open = manualOpen ?? defaultOpen;
  const [showCompleted, setShowCompleted] = useState(false);

  const statusLabel =
    thread.state === "warn"
      ? thread.warnCount > 0 && thread.stoppedCount === thread.warnCount
        ? t("sw.stopped")
        : t("sw.interrupted")
      : thread.state === "moving"
        ? t("sw.moving")
        : thread.state === "done"
          ? t("sw.done")
          : t("sw.not_started");

  const dotClass =
    thread.state === "warn"
      ? "bg-warn"
      : thread.state === "moving"
        ? "bg-brand"
        : thread.state === "done"
          ? "bg-success"
          : "bg-foreground/25";

  const goalText =
    thread.summary ||
    thread.list
      .map((m) => memberTaskTitle(m, 72))
      .filter(Boolean)
      .slice(0, 2)
      .join(" · ");
  // 已完工线程在折叠态隐藏摘要，缩成单行避免历史卡片墙拖长总览。
  const showGoal = Boolean(goalText && (thread.state !== "done" || open));

  const activeMember =
    thread.list.find((m) => taskVisualOf(memberState(m)) === "blocked") ??
    thread.list.find((m) => taskVisualOf(memberState(m)) === "working") ??
    thread.list.find((m) => Boolean(m.last_post?.text));
  const nowLine = thread.state !== "done" && activeMember ? memberLiveNote(activeMember, cwd) : "";

  const activeItems = thread.list.filter((m) => taskVisualOf(memberState(m)) !== "done");
  const doneItems = thread.list.filter((m) => taskVisualOf(memberState(m)) === "done");
  // 未完工线程内已完成项达到 3 条时折叠收纳，把视线留给阻塞、运行与排队中的任务。
  const foldDone = thread.state !== "done" && doneItems.length >= 3;
  const primaryItems = foldDone ? activeItems : thread.list;

  return (
    <article
      className={cn(
        "rounded-xl px-4 py-3 transition-colors",
        thread.state === "done" ? "bg-code/55" : "bg-code",
      )}
    >
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setManualOpen(!open)}
        className="flex w-full items-center gap-2 text-left"
      >
        <span aria-hidden="true" className={cn("size-1.5 shrink-0 rounded-full", dotClass)} />
        <span className="flex min-w-0 flex-1 items-baseline gap-2">
          <span className="truncate text-sm font-medium text-foreground">{thread.name}</span>
          <span
            className={cn(
              "shrink-0 text-xs",
              thread.state === "warn" ? "font-medium text-warn" : "text-muted-foreground",
            )}
          >
            {statusLabel}
          </span>
        </span>
        <span className="flex shrink-0 items-center gap-2 font-mono text-xs tabular-nums text-muted-foreground">
          <MiniProgressBar
            done={thread.doneCount}
            running={thread.workingCount}
            blocked={thread.warnCount}
            queued={thread.queuedCount}
          />
          <span>
            {thread.doneCount}/{thread.list.length}
          </span>
          <ChevronRightIcon
            className={cn(
              "size-3.5 text-text-tertiary transition-transform duration-150",
              open && "rotate-90",
            )}
          />
        </span>
      </button>

      {showGoal && (
        <p className="mt-1 truncate pl-3.5 text-ui text-muted-foreground" title={goalText}>
          {goalText}
        </p>
      )}

      {nowLine && (
        <p className="mt-1.5 truncate pl-3.5 text-xs text-muted-foreground" title={nowLine}>
          <span className="mr-1.5 font-medium text-foreground/75">{t("sw.now")}</span>
          <span>{nowLine}</span>
        </p>
      )}

      <FoldPanel open={open}>
        <div className="mt-2.5 ml-3.5 border-t border-border-subtle pt-2.5">
          {primaryItems.length > 0 && (
            <ul className="space-y-1.5">
              {primaryItems.map((m) => (
                <ThreadMemberRow key={m.name} member={m} rootId={rootId} />
              ))}
            </ul>
          )}

          {foldDone && (
            <div className={cn(primaryItems.length > 0 && "mt-2")}>
              <button
                type="button"
                aria-expanded={showCompleted}
                onClick={() => setShowCompleted((v) => !v)}
                className="inline-flex items-center gap-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
              >
                <ChevronRightIcon
                  className={cn(
                    "size-3 text-text-tertiary transition-transform duration-150",
                    showCompleted && "rotate-90",
                  )}
                />
                <span>
                  {t(showCompleted ? "sw.hide_completed" : "sw.show_completed", {
                    n: doneItems.length,
                  })}
                </span>
              </button>
              <FoldPanel open={showCompleted}>
                <ul className="mt-1.5 space-y-1.5">
                  {doneItems.map((m) => (
                    <ThreadMemberRow key={m.name} member={m} rootId={rootId} />
                  ))}
                </ul>
              </FoldPanel>
            </div>
          )}
        </div>
      </FoldPanel>
    </article>
  );
}

/** Threads 区域：默认展开阻塞与首个活跃线程；已完成线程超 2 条时归档至底部可折叠分组。 */
export function ThreadsSection({
  threads,
  rootId,
  cwd,
}: {
  threads: ThreadGroup[];
  rootId: string;
  cwd?: string;
}) {
  const t = useT();
  const [manualDoneOpen, setManualDoneOpen] = useState<boolean | null>(null);

  if (!threads.length) return null;

  const activeThreads = threads.filter((th) => th.state !== "done");
  const doneThreads = threads.filter((th) => th.state === "done");
  const firstMovingName = activeThreads.find((th) => th.state === "moving")?.name;
  const archiveDone = doneThreads.length > 2;
  const doneOpen = manualDoneOpen ?? activeThreads.length === 0;

  return (
    <section aria-label={t("sw.threads")} className="flex flex-col gap-2 pt-1">
      <h3 className="px-0.5 text-2xs font-medium text-text-tertiary">{t("sw.threads")}</h3>

      {activeThreads.map((thread) => (
        <ThreadCard
          key={thread.name}
          thread={thread}
          rootId={rootId}
          cwd={cwd}
          defaultOpen={thread.state === "warn" || thread.name === firstMovingName}
        />
      ))}

      {!archiveDone &&
        doneThreads.map((thread) => (
          <ThreadCard
            key={thread.name}
            thread={thread}
            rootId={rootId}
            cwd={cwd}
            defaultOpen={false}
          />
        ))}

      {archiveDone && (
        <div className="pt-0.5">
          <button
            type="button"
            aria-expanded={doneOpen}
            onClick={() => setManualDoneOpen(!doneOpen)}
            className="inline-flex items-center gap-1.5 rounded-lg px-1.5 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-surface-hover hover:text-foreground"
          >
            <ChevronRightIcon
              className={cn(
                "size-3.5 text-text-tertiary transition-transform duration-150",
                doneOpen && "rotate-90",
              )}
            />
            <span>{t("sw.completed_threads")}</span>
            <span className="font-mono text-2xs tabular-nums text-text-tertiary">
              {doneThreads.length}
            </span>
          </button>

          <FoldPanel open={doneOpen}>
            <div className="mt-1.5 flex flex-col gap-2">
              {doneThreads.map((thread) => (
                <ThreadCard
                  key={thread.name}
                  thread={thread}
                  rootId={rootId}
                  cwd={cwd}
                  defaultOpen={false}
                />
              ))}
            </div>
          </FoldPanel>
        </div>
      )}
    </section>
  );
}

export function TeamFilterBar({
  workers,
  selected,
  onSelect,
}: {
  workers: SwarmMember[];
  selected: string | null;
  onSelect: (name: string | null) => void;
}) {
  const t = useT();
  if (workers.length < 2) return null;

  return (
    <section aria-label={t("sw.team")} className="flex flex-col gap-2 pt-1">
      <h3 className="px-0.5 text-2xs font-medium text-text-tertiary">{t("sw.team")}</h3>
      <div className="flex flex-wrap items-start gap-2.5">
        <button
          type="button"
          aria-pressed={selected === null}
          onClick={() => onSelect(null)}
          className="group/bee flex w-[52px] flex-col items-center gap-1 text-center"
        >
          <MiniSwarmTile
            names={workers.slice(0, 3).map((m) => m.name)}
            selected={selected === null}
          />
          <span
            className={cn(
              "w-full truncate text-2xs transition-colors",
              selected === null
                ? "font-medium text-foreground"
                : "text-muted-foreground group-hover/bee:text-foreground",
            )}
          >
            {t("sw.all")}
          </span>
        </button>

        {workers.map((m) => {
          const st = memberState(m);
          const isSel = selected === m.name;
          const dot =
            st === "interrupted" || st === "user" || st === "stopped"
              ? "warn"
              : st === "working"
                ? "working"
                : null;
          return (
            <button
              key={m.name}
              type="button"
              aria-label={`@${m.name} · ${t(`sw.${st}`)}`}
              aria-pressed={isSel}
              title={`@${m.name} · ${t(`sw.${st}`)} · ${m.model}`}
              onClick={() => onSelect(isSel ? null : m.name)}
              className="group/bee flex w-[52px] flex-col items-center gap-1 text-center"
            >
              <BeeTile
                name={m.name}
                pose={memberBeePose(m)}
                size="sm"
                selected={isSel}
                statusDot={dot}
              />
              <span
                className={cn(
                  "w-full truncate text-2xs transition-colors",
                  isSel
                    ? "font-medium text-foreground"
                    : "text-muted-foreground group-hover/bee:text-foreground",
                )}
              >
                {m.name}
              </span>
            </button>
          );
        })}
      </div>
    </section>
  );
}
