// Overview 子区块：结构化报错解析、范围重叠分组告警与里程碑卡片。

import { ChevronRightIcon } from "lucide-react";
import { useState } from "react";
import { FoldPanel } from "@/components/common/motion";
import { DiffStat, relativeToCwd } from "@/components/panels/diff-file";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { SwarmBoard, SwarmEvidence, SwarmMember } from "@/protocol/types";
import { PostMarkdown, stripLeadingMentions } from "./post-body";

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
            onClick={() => setOpen((v) => !v)}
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
          <div className="flex flex-col gap-2 rounded-lg bg-background/70 p-2.5 ring-1 ring-inset ring-border-subtle">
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
                      className="rounded bg-background/70 px-1.5 py-0.5 font-mono text-2xs text-foreground ring-1 ring-inset ring-border-subtle"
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

function tagVariant(tag: EvidenceTag): "success" | "warn" | "brand" {
  if (tag === "done") return "success";
  if (tag === "review" || tag === "user") return "brand";
  return "warn";
}

export function MilestoneItem({
  item,
  jump,
}: {
  item: SwarmEvidence;
  jump: (seq: number) => void;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(false);
  const parsed = parseEvidence(item.text);
  const isLong = parsed.body.length > 260 || parsed.body.split("\n", 6).length >= 6;

  return (
    <article className="flex flex-col gap-1.5 px-3.5 py-3 text-xs">
      <header className="flex flex-wrap items-center gap-2">
        <button
          type="button"
          className="shrink-0 whitespace-nowrap font-mono font-medium text-brand hover:underline"
          onClick={() => jump(item.seq)}
        >
          #{item.seq}
        </button>
        {parsed.author && <span className="font-medium text-foreground">@{parsed.author}</span>}
        {parsed.tag && <Badge variant={tagVariant(parsed.tag)}>{parsed.tag}</Badge>}
      </header>
      <div className={cn("relative", isLong && !expanded && "max-h-28 overflow-hidden")}>
        <PostMarkdown
          text={parsed.body}
          jump={jump}
          className="text-xs leading-relaxed text-muted-foreground"
        />
        {isLong && !expanded && (
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-x-0 bottom-0 h-8 bg-gradient-to-t from-card to-transparent"
          />
        )}
      </div>
      {isLong && (
        <button
          type="button"
          onClick={() => setExpanded((v) => !v)}
          className="self-start text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
        >
          {t(expanded ? "sw.shorten" : "sw.expand")}
        </button>
      )}
    </article>
  );
}

/** 仅当存在比最新 Milestone 更新的普通消息时展示单行最新动态速览，避免与 Milestones 重复。 */
export function latestNonDuplicateRecent(board: SwarmBoard): SwarmEvidence | null {
  const latest = board.recent?.[0];
  if (!latest) return null;
  const newestMilestone = board.decisions.at(-1)?.seq ?? 0;
  return latest.seq > newestMilestone ? latest : null;
}
