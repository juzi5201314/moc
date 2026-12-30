// 侧边轮次刻度轨（Turn Rail）的数据投影与文本摘要工具。
// 与后端 `crates/moc-core/src/session/history/work.rs` 共用同一摘要口径，确保历史窗口条目与实时轮次观感一致。

import { planFeedbackTitle } from "@/lib/plan-feedback";
import type { Turn } from "@/lib/turn";
import type { HistoryTurnOutline } from "@/protocol/types";

const OUTLINE_PROMPT_CHARS = 140;
const OUTLINE_REPLY_CHARS = 180;

export type HistoryTurnRailItem = {
  kind: "history";
  key: string;
  turnOffset: number;
  entryId: string;
  atMs: number;
  prompt: string;
  reply: string;
};

export type LiveTurnRailItem = {
  kind: "live";
  key: string;
  turnId: string;
  entryId?: string;
  atMs: number;
  prompt: string;
  reply: string;
};

export type TurnRailItem = HistoryTurnRailItem | LiveTurnRailItem;

/** 只保留挂载页的用户轮次起点。页内偏移不受前面各页高度变化影响。 */
export type HistoryRail = {
  pages: Map<number, { key: string; top: number }[]>;
  refresh?: () => void;
};

export type ResolveRailIndex = (
  probePx: number,
  historyIndexAt: (localY: number) => number | null,
) => number | null;

/** 返回用户轮次在 DOM（`data-turn-rail-key`）与 Turn Rail 条目共用的稳定定位键。 */
export function turnRailAnchorKey(turn: { id: string; user?: { entryId?: string } }): string {
  return turn.user?.entryId ? `entry:${turn.user.entryId}` : `turn:${turn.id}`;
}

function stripLinePrefix(raw: string): string {
  let line = raw;
  for (;;) {
    if (line.startsWith(">")) {
      line = line.slice(1).trimStart();
      continue;
    }
    let hashes = 0;
    while (hashes < 6 && line.charCodeAt(hashes) === 35) hashes++;
    if (hashes > 0 && line.charCodeAt(hashes) === 32) {
      line = line.slice(hashes + 1).trimStart();
      continue;
    }
    if (line.startsWith("- ") || line.startsWith("* ") || line.startsWith("+ ")) {
      line = line.slice(2).trimStart();
      continue;
    }
    return line;
  }
}

/** 折叠空白、按需剥离轻量 Markdown 标记并按 Unicode 字符数截断，单遍扫描提前终止。 */
export function compactPreview(raw: string, maxChars: number, stripMd: boolean): string {
  let out = "";
  let chars = 0;
  let pendingSpace = false;
  let truncated = false;

  const pushChar = (ch: string): boolean => {
    if (/\s/.test(ch)) {
      if (out.length > 0) pendingSpace = true;
      return false;
    }
    if (chars >= maxChars) {
      truncated = true;
      return true;
    }
    if (pendingSpace) {
      out += " ";
      chars++;
      pendingSpace = false;
      if (chars >= maxChars) {
        truncated = true;
        return true;
      }
    }
    out += ch;
    chars++;
    return false;
  };

  const pushPlain = (text: string): boolean => {
    for (const ch of text) {
      if (pushChar(ch)) return true;
    }
    return false;
  };

  const pushMarkdownInline = (line: string): boolean => {
    let i = 0;
    while (i < line.length) {
      const two = line.slice(i, i + 2);
      if (two === "**" || two === "__" || two === "~~") {
        i += 2;
        continue;
      }
      const ch = line[i];
      if (ch === "`") {
        i++;
        continue;
      }
      if ((ch === "!" && line[i + 1] === "[") || ch === "[") {
        const labelStart = i + (ch === "!" ? 2 : 1);
        const closeBracket = line.indexOf("](", labelStart);
        if (closeBracket >= 0) {
          const urlStart = closeBracket + 2;
          const closeParen = line.indexOf(")", urlStart);
          if (closeParen >= 0) {
            if (pushMarkdownInline(line.slice(labelStart, closeBracket))) return true;
            i = closeParen + 1;
            continue;
          }
        }
      }
      const cp = line.codePointAt(i);
      const unit = cp !== undefined && cp > 0xffff ? line.slice(i, i + 2) : ch;
      if (pushChar(unit)) return true;
      i += unit.length;
    }
    return false;
  };

  if (!stripMd) {
    pushPlain(raw);
  } else {
    const lines = raw.split(/\r?\n/);
    for (const rawLine of lines) {
      const trimmed = rawLine.trim();
      if (!trimmed || trimmed.startsWith("```") || trimmed.startsWith("~~~")) continue;
      if (pushMarkdownInline(stripLinePrefix(trimmed))) break;
      if (out.length > 0) pendingSpace = true;
    }
  }

  return truncated ? `${out.trimEnd()}…` : out;
}

export function summarizeLiveUserTurn(turn: Turn): LiveTurnRailItem | null {
  const user = turn.user;
  if (!user) return null;
  let prompt = compactPreview(
    planFeedbackTitle(user.text) ?? user.text,
    OUTLINE_PROMPT_CHARS,
    false,
  );
  if (!prompt) {
    const firstAttachment = user.attachments?.[0];
    if (firstAttachment) {
      const fallback =
        firstAttachment.ref ??
        firstAttachment.path.split("/").filter(Boolean).at(-1) ??
        firstAttachment.path;
      prompt = compactPreview(fallback, OUTLINE_PROMPT_CHARS, false);
    } else if (user.images.length > 0 || (user.omittedImages ?? 0) > 0) {
      prompt = "[Image]";
    }
  }

  let reply = "";
  for (let i = turn.texts.length - 1; i >= 0; i--) {
    const text = turn.texts[i].text;
    if (text.trim()) {
      reply = compactPreview(text, OUTLINE_REPLY_CHARS, true);
      if (reply) break;
    }
  }

  return {
    kind: "live",
    key: turnRailAnchorKey(turn),
    turnId: turn.id,
    entryId: user.entryId,
    atMs: user.atMs,
    prompt,
    reply,
  };
}

export function sameLiveRailItem(a: LiveTurnRailItem, b: LiveTurnRailItem): boolean {
  return (
    a.key === b.key &&
    a.turnId === b.turnId &&
    a.entryId === b.entryId &&
    a.atMs === b.atMs &&
    a.prompt === b.prompt &&
    a.reply === b.reply
  );
}

export function mergeTurnRailItems(
  earlierOutline: readonly HistoryTurnOutline[] | undefined,
  liveItems: readonly LiveTurnRailItem[],
): TurnRailItem[] {
  if (!earlierOutline?.length) return liveItems.slice();
  const liveEntryIds = new Set<string>();
  for (const item of liveItems) {
    if (item.entryId) liveEntryIds.add(item.entryId);
  }
  const merged: TurnRailItem[] = [];
  for (const entry of earlierOutline) {
    if (liveEntryIds.has(entry.entry_id)) continue;
    merged.push({
      kind: "history",
      key: `entry:${entry.entry_id}`,
      turnOffset: entry.turn_offset,
      entryId: entry.entry_id,
      atMs: entry.at_ms,
      prompt: planFeedbackTitle(entry.prompt) ?? entry.prompt,
      reply: entry.reply ?? "",
    });
  }
  for (const item of liveItems) merged.push(item);
  return merged;
}

/** 在历史前缀中二分查找不晚于 `turnOffset` 的最后一个用户轮次下标（用于未挂载历史页的快速滚屏估计）。 */
export function findNearestHistoryRailIndex(
  items: readonly TurnRailItem[],
  turnOffset: number,
): number {
  let lo = 0;
  let hi = items.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const item = items[mid];
    if (item.kind === "history" && item.turnOffset <= turnOffset) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  if (lo > 0) return lo - 1;
  return items.length > 0 ? 0 : -1;
}
