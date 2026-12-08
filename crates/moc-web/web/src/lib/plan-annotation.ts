// 计划批注与版本链的纯函数：建议围栏解析、选区→源码行映射、批注覆盖判断、状态元信息与版本链推导。
//
// 行号一律是计划源码的 1-based 行；与 TUI 共用同一套语义：协议不解析批注正文，
// `suggestion` 围栏只是前端给出「替换文本」的约定（GitHub PR 的写法）。

import type { MsgKey } from "@/lib/i18n";
import type { PlanAnnotation, PlanInfo, PlanStatus } from "@/protocol/types";

/** 计划源码行；与 Rust `str::lines()` 对齐（末尾换行不多出一行）。 */
export function sourceLines(markdown: string): string[] {
  if (markdown.length === 0) return [];
  const body = markdown.endsWith("\n") ? markdown.slice(0, -1) : markdown;
  return body.split("\n");
}

/** 选区锚定的源码行范围。 */
export type PlanLineRange = { startLine: number; endLine: number };

/** 格式化 1-based 行号范围：单行 `L12`，多行 `L12–18`。 */
export function formatLineRange(startLine: number, endLine: number): string {
  return startLine === endLine ? `L${startLine}` : `L${startLine}–${endLine}`;
}

/** 计划状态统一展示元信息，供 PlanCard、PlanReview 与 OverviewPanel 共用。 */
export type PlanStatusMeta = {
  label: MsgKey;
  /** Overview Panel 等紧凑列表用的短标签（如 draft 显示 Draft）。 */
  shortLabel: MsgKey;
  tone: string;
  badgeVariant: "brand" | "success" | "warn" | "secondary";
  /** 列表排序权重（越小越靠前）。 */
  rank: number;
};

export const PLAN_STATUS_META: Record<PlanStatus, PlanStatusMeta> = {
  submitted: {
    label: "planst.submitted",
    shortLabel: "ov.plan_pending",
    tone: "text-brand",
    badgeVariant: "brand",
    rank: 0,
  },
  revised: {
    label: "planst.revised",
    shortLabel: "planst.revised",
    tone: "text-warn",
    badgeVariant: "warn",
    rank: 1,
  },
  draft: {
    label: "planst.draft",
    shortLabel: "ov.plan_draft",
    tone: "text-text-tertiary",
    badgeVariant: "secondary",
    rank: 2,
  },
  approved: {
    label: "planst.approved",
    shortLabel: "ov.plan_approved",
    tone: "text-success",
    badgeVariant: "success",
    rank: 3,
  },
  rejected: {
    label: "planst.rejected",
    shortLabel: "planst.rejected",
    tone: "text-text-tertiary",
    badgeVariant: "secondary",
    rank: 4,
  },
  superseded: {
    label: "planst.superseded",
    shortLabel: "planst.superseded",
    tone: "text-text-tertiary",
    badgeVariant: "secondary",
    rank: 5,
  },
};

/** 计划版本链：沿 `previous_plan_id` 双向收集同源演进版本并按版本号升序排列。 */
export type PlanVersionChain = {
  versions: PlanInfo[];
  previous?: PlanInfo;
  newer?: PlanInfo;
  latest: PlanInfo;
};

export function planVersionChain(plans: readonly PlanInfo[], current: PlanInfo): PlanVersionChain {
  const byId = new Map(plans.map((item) => [item.plan_id, item]));
  const nextByPrev = new Map<string, PlanInfo>();
  for (const item of plans) {
    if (item.previous_plan_id) nextByPrev.set(item.previous_plan_id, item);
  }

  // 先一路回溯到链头（防止环路）。
  const visited = new Set<string>();
  let head: PlanInfo = current;
  while (head.previous_plan_id && !visited.has(head.plan_id)) {
    visited.add(head.plan_id);
    const parent = byId.get(head.previous_plan_id);
    if (!parent) break;
    head = parent;
  }

  // 再沿后继链向后收集。
  const versions: PlanInfo[] = [];
  const seen = new Set<string>();
  let cursor: PlanInfo | undefined = head;
  while (cursor && !seen.has(cursor.plan_id)) {
    seen.add(cursor.plan_id);
    versions.push(cursor);
    cursor = nextByPrev.get(cursor.plan_id);
  }
  if (!seen.has(current.plan_id)) versions.push(current);

  const previous = current.previous_plan_id ? byId.get(current.previous_plan_id) : undefined;
  const newer = nextByPrev.get(current.plan_id);
  const latest = versions.at(-1) ?? current;
  return { versions, previous, newer, latest };
}

/** `/confirm-plan` 选择要打开的计划：优先最新待审，其次最新计划。 */
export function pickConfirmPlan(plans: readonly PlanInfo[] | undefined): PlanInfo | undefined {
  if (!plans || plans.length === 0) return undefined;
  const submitted = plans.filter((item) => item.status === "submitted");
  const pool = submitted.length > 0 ? submitted : plans;
  return pool.toSorted((left, right) => (right.version ?? 0) - (left.version ?? 0))[0];
}

/** 检查计划正文第一行非空内容是否已是与 `title` 等价的一级标题，避免标题重复呈现两遍。 */
export function hasLeadingMatchingTitle(markdown: string, title: string): boolean {
  const normalizedTitle = title.replace(/\s+/g, " ").trim().toLowerCase();
  if (!normalizedTitle) return true;
  for (const raw of markdown.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    const match = /^#\s+(.+?)\s*#*$/.exec(line);
    if (!match) return false;
    const heading = match[1]
      .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
      .replace(/[`*_]/g, "")
      .replace(/\s+/g, " ")
      .trim()
      .toLowerCase();
    return heading === normalizedTitle;
  }
  return false;
}

/**
 * 从批注正文里拆出 `suggestion` 围栏：`note` 是栅栏外的意见，`suggestion` 是建议文本。
 * 没有围栏时返回 `null`。
 */
export function splitSuggestion(body: string): { note: string; suggestion: string } | null {
  const match = body.match(/```suggestion[^\n]*\n([\s\S]*?)\n?```/);
  if (!match) return null;
  const note = body.replace(match[0], "").trim();
  return { note, suggestion: match[1] };
}

/** 把建议改法写进 `suggestion` 围栏；已有围栏时原地替换。 */
export function appendSuggestion(body: string, replacement: string): string {
  const fence = `\`\`\`suggestion\n${replacement}\n\`\`\``;
  const existing = splitSuggestion(body);
  if (existing) {
    return body.replace(/```suggestion[^\n]*\n[\s\S]*?\n?```/, fence);
  }
  const note = body.trimEnd();
  return note.length > 0 ? `${note}\n\n${fence}` : fence;
}

/** 这一行（1-based）是否落在某条批注里。 */
export function annotationAt(
  annotations: PlanAnnotation[],
  line: number,
): PlanAnnotation | undefined {
  return annotations.find(
    (annotation) => annotation.start_line <= line && line <= annotation.end_line,
  );
}

/** 元素上记录的行范围（由 `data-line-start` / `data-line-end` 提供）。 */
export function blockRangeFrom(element: Element | null): PlanLineRange | null {
  const block = element?.closest<HTMLElement>("[data-line-start][data-line-end]");
  if (!block) return null;
  const startLine = Number(block.dataset.lineStart);
  const endLine = Number(block.dataset.lineEnd);
  if (!Number.isFinite(startLine) || !Number.isFinite(endLine)) return null;
  return { startLine, endLine };
}

/**
 * 把浏览器选区换算成计划源码行：取选区两端最近的锚点块，覆盖两块的整个范围。
 *
 * 渲染后的 markdown 无法逐字还原源码列位，块级范围是稳定且可核对的粒度。
 */
export function rangeFromSelection(selection: Selection | null): PlanLineRange | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const quote = selection.toString().trim();
  if (quote.length === 0) return null;
  const range = selection.getRangeAt(0);
  const start = blockRangeFrom(
    range.startContainer.nodeType === Node.ELEMENT_NODE
      ? (range.startContainer as Element)
      : range.startContainer.parentElement,
  );
  const end = blockRangeFrom(
    range.endContainer.nodeType === Node.ELEMENT_NODE
      ? (range.endContainer as Element)
      : range.endContainer.parentElement,
  );
  if (!start && !end) return null;
  if (!start || !end) {
    const only = (start ?? end) as PlanLineRange;
    return { startLine: only.startLine, endLine: only.endLine };
  }
  const startLine = Math.min(start.startLine, end.startLine);
  const endLine = Math.max(start.endLine, end.endLine);
  return { startLine, endLine };
}

/** 选区文本，供批注卡片回显原文。 */
export function selectionQuote(selection: Selection | null): string {
  return selection?.toString().trim() ?? "";
}

export type PlanSelectionInfo = {
  range: PlanLineRange;
  quote: string;
  /** 相对于定位容器（`offsetHost`）的选区边界矩形，供浮动批注气泡精准锚定。 */
  rect: { top: number; bottom: number; left: number; width: number };
};

/** 仅当浏览器选区落在计划正文容器内（且不在内联批注槽内）时提取行范围、引文与定位矩形。 */
export function selectionDetails(
  selection: Selection | null,
  markdownHost: HTMLElement | null,
  offsetHost: HTMLElement | null,
): PlanSelectionInfo | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0 || !markdownHost) {
    return null;
  }
  const domRange = selection.getRangeAt(0);
  if (
    !markdownHost.contains(domRange.startContainer) ||
    !markdownHost.contains(domRange.endContainer)
  ) {
    return null;
  }
  const startEl =
    domRange.startContainer.nodeType === Node.ELEMENT_NODE
      ? (domRange.startContainer as Element)
      : domRange.startContainer.parentElement;
  const endEl =
    domRange.endContainer.nodeType === Node.ELEMENT_NODE
      ? (domRange.endContainer as Element)
      : domRange.endContainer.parentElement;
  if (startEl?.closest("[data-plan-inline-slot]") || endEl?.closest("[data-plan-inline-slot]")) {
    return null;
  }

  const range = rangeFromSelection(selection);
  const quote = selectionQuote(selection);
  if (!range || !quote) return null;

  const clientRect = domRange.getBoundingClientRect();
  const hostRect = (offsetHost ?? markdownHost).getBoundingClientRect();
  const scrollTop = (offsetHost ?? markdownHost).scrollTop;
  const scrollLeft = (offsetHost ?? markdownHost).scrollLeft;

  return {
    range,
    quote,
    rect: {
      top: clientRect.top - hostRect.top + scrollTop,
      bottom: clientRect.bottom - hostRect.top + scrollTop,
      left: clientRect.left - hostRect.left + scrollLeft,
      width: clientRect.width,
    },
  };
}
