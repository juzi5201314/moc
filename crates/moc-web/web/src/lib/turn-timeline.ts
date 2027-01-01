// 时间线只顺序消费片段。折叠只改变相邻片段的层级，展开所有行必须得到原顺序。
import type { Block } from "@/lib/transcript-model";
import { insertNotes } from "@/lib/transcript-notes";
import { groupTurns, isLiveWaitNotice, type Segment, type Turn } from "@/lib/turn";
import type { HistoryWork } from "@/protocol/types";

type TextBlock = Extract<Block, { kind: "text" }>;
type TextSegment = Extract<Segment, { kind: "text" }>;
type Pinned =
  | Extract<Segment, { kind: "plan" | "yield" | "note" }>
  | (Extract<Segment, { kind: "notice" }> & { inline?: false });

export type WorkRun = {
  kind: "work";
  id: string;
  segments: Segment[];
  blocks: Block[];
  startMs?: number;
  durationMs?: number;
  /** 无独立卡片的交付工具也会结束当前工作段。 */
  deliveredAt?: number;
};

type ProcessPart = WorkRun | TextSegment;
type HistorySegment = Extract<Segment, { kind: "history-work" }>;
export type TurnPart = ProcessPart | Pinned | HistorySegment;
type WorkGroup = {
  kind: "group";
  id: string;
  inner: ProcessPart[];
  blocks: Block[];
  durationMs?: number;
};

type WorkRow = WorkRun | WorkGroup | Segment;
/** 轮次开始的时刻：用户块优先，续接轮退回首个带时间戳的块。 */
function turnStartMs(turn: Turn): number | undefined {
  if (turn.user) return turn.user.atMs;
  for (const block of turn.activity) {
    if ("atMs" in block && block.atMs !== undefined) return block.atMs;
  }
  return undefined;
}

/**
 * 一轮的耗时。实时轮带 footer.durationMs；回放历史会话没有这一项，
 * 用 footer 与轮次开始的时刻推算。
 */
export function turnDurationMs(turn: Turn): number | undefined {
  if (turn.footer?.durationMs !== undefined) return turn.footer.durationMs;
  if (!turn.footer) return undefined;
  const startedAt = turnStartMs(turn);
  return startedAt === undefined ? undefined : Math.max(1000, turn.footer.atMs - startedAt);
}

/** 推算一组活动或正文块中最晚的结束时间戳（用于缺 footer 的中断轮补算已工作时长）。 */
function lastActivityEndMs(
  blocks: readonly Block[],
  texts: readonly TextBlock[] = [],
): number | undefined {
  let latest: number | undefined;
  const push = (ms: number | undefined) => {
    if (ms !== undefined && (latest === undefined || ms > latest)) latest = ms;
  };
  for (const block of blocks) {
    if (block.kind === "tool" || block.kind === "reasoning") {
      if (block.atMs !== undefined) push(block.atMs + (block.durationMs ?? 0));
    } else if (block.kind === "text") {
      push(block.endMs ?? block.startMs);
    } else if ("atMs" in block && block.atMs !== undefined) {
      push(block.atMs);
    }
  }
  for (const block of texts) {
    push(block.endMs ?? block.startMs);
  }
  return latest;
}

/**
 * 外层「工作了」的时长：与内层同一口径，算到最终回复的首个增量；
 * 没有最终回复或缺首字时间窗时止于 footer 时刻（与 workParts 末段一致，避免同轮重试、
 * 续跑或重连后 footer.durationMs 只计入最后一次提示而比内层段更短）；
 * 缺 footer 的中断轮退回最后一个有时间戳的活动结束时刻；全缺时退回整轮耗时。
 */
export function workDurationMs(turn: Turn, final: TextBlock | undefined): number | undefined {
  const startedAt = turnStartMs(turn);
  const endMs = final?.startMs ?? turn.footer?.atMs ?? lastActivityEndMs(turn.activity, turn.texts);
  if (endMs !== undefined && startedAt !== undefined && endMs >= startedAt) {
    return Math.max(1000, endMs - startedAt);
  }
  return turnDurationMs(turn);
}

/** 常显内容单独占行，不再从已组好的工作段里抽出重排。 */
export function pinnedSegment(segment: Segment): segment is Pinned {
  if (segment.kind === "notice") return !segment.inline;
  return segment.kind === "yield" || segment.kind === "plan" || segment.kind === "note";
}

function boundaryTime(part: Pinned | TextSegment | HistorySegment): number | undefined {
  if (part.kind === "text") return part.block.startMs;
  if (part.kind === "yield" && part.block.atMs !== undefined) {
    return part.block.atMs + (part.block.durationMs ?? 0);
  }
  return part.block.atMs;
}

function resumeTime(part: Pinned | TextSegment | HistorySegment): number | undefined {
  switch (part.kind) {
    case "plan":
      return part.block.resumeMs;
    case "history-work":
    case "yield":
      return undefined;
    case "text":
      return part.deliveredAt === undefined ? part.block.endMs : undefined;
    default:
      return part.block.atMs;
  }
}

function duration(from?: number, to?: number): number | undefined {
  if (from !== undefined && to !== undefined) return Math.max(1000, to - from);
}

/** 第一层只合并连续活动。正文和独立行始终切段，时间戳缺失也不会改变顺序。 */
export function workParts(turn: Turn, separateHistory = false): TurnPart[] {
  const parts: TurnPart[] = [];
  let from = turnStartMs(turn);
  let run: WorkRun | undefined;
  let pastDelivery = false;
  function close(to?: number) {
    if (!run) return;
    run.durationMs = duration(run.startMs, to);
    run = undefined;
  }
  for (const segment of turn.segments) {
    if (segment === turn.delivery) pastDelivery = true;
    if (
      segment.kind === "text" ||
      pinnedSegment(segment) ||
      (separateHistory && segment.kind === "history-work" && segment.block.work.has_text)
    ) {
      close(boundaryTime(segment));
      parts.push(segment);
      from = resumeTime(segment);
      continue;
    }
    const blocks = "blocks" in segment ? segment.blocks : [segment.block];
    if (!run) {
      const previous = parts.at(-1);
      const resumed = previous?.kind !== "text" || previous.deliveredAt !== undefined;
      const startMs = from ?? (resumed && "atMs" in blocks[0] ? blocks[0].atMs : undefined);
      run = { kind: "work", id: segment.id, segments: [], blocks: [], startMs };
      parts.push(run);
    }
    run.segments.push(segment);
    for (const block of blocks) run.blocks.push(block);
    if (segment.kind === "activity") {
      const end = segment === turn.delivery ? turn.footer?.atMs : segment.deliveredAt;
      if (end !== undefined) {
        run.deliveredAt = end;
        close(end);
        from = undefined;
      }
    }
  }
  // 尾注只给本次交付计时，异步补到的活动不继承这次收尾的时刻。
  if (run && !pastDelivery) close(turn.footer?.atMs ?? lastActivityEndMs(run.blocks));
  return parts;
}

/** 第二层只能收起交付前连续的过程，不能把任何后到活动移到交付前面。 */
function foldDelivered(turn: Turn, parts: TurnPart[], delivery: Segment | undefined): WorkRow[] {
  const rows: WorkRow[] = [];
  let pending: ProcessPart[] = [];
  let start = turnStartMs(turn);
  function flush(boundary?: TurnPart) {
    const inner = pending;
    pending = [];
    const first = inner[0];
    if (!first) return;
    // 等待、失败和中途插入的常显消息不算交付，保留各段正文与工作行。
    if (!boundary || boundary.kind === "note" || boundary.kind === "notice") {
      for (const part of inner) rows.push(part);
      return;
    }
    const from = start ?? (first.kind === "work" ? first.startMs : first.block.startMs);
    const end = boundary.kind === "work" ? boundary.deliveredAt : boundaryTime(boundary);
    const durationMs =
      !rows.length && boundary === delivery
        ? workDurationMs(turn, boundary.kind === "text" ? boundary.block : undefined)
        : duration(from, end ?? (boundary.kind === "text" ? boundary.deliveredAt : undefined));
    if (inner.length === 1 && first.kind === "work") {
      // 单段沿用实时行的身份和树位，避免收尾时再套一层折叠。
      rows.push({ ...first, durationMs: durationMs ?? first.durationMs });
      return;
    }
    rows.push({
      kind: "group",
      id: `turn-fold:${first.id}`,
      inner,
      blocks: inner.flatMap((part) => (part.kind === "work" ? part.blocks : [])),
      durationMs,
    });
  }
  for (const part of parts) {
    if (part.kind === "work") {
      pending.push(part);
      if (part.deliveredAt !== undefined) {
        flush(part);
        start = undefined;
      }
      continue;
    }
    if (part.kind === "text" && part !== delivery && part.deliveredAt === undefined) {
      pending.push(part);
      continue;
    }
    flush(part);
    rows.push(part);
    start = resumeTime(part);
  }
  flush();
  return rows;
}

export function turnTimeline(turn: Turn, live = false, separateWork = false) {
  const errorNotice = turn.segments.findLast(
    (part) => part.kind === "notice" && !part.inline && part.block.tone === "error",
  );
  const delivery = live || errorNotice ? undefined : turn.delivery;
  const parts = workParts(turn, separateWork);
  const shell = turn.activity[0]?.kind === "bash" && !turn.user;
  const folded = shell ? turn.segments : foldDelivered(turn, parts, delivery);
  const rows = separateWork
    ? folded.flatMap<WorkRow>((row) => (row.kind === "group" ? row.inner : [row]))
    : folded;
  return {
    rows,
    // 重试等临时等待提示仍独立显示，但不结束前面的活跃工作段。
    active: live
      ? parts.findLast((part) => part.kind !== "notice" || !isLiveWaitNotice(part.block))
      : undefined,
    hasProcess: rows.some(
      (row) => row.kind === "work" || row.kind === "group" || row.kind === "history-work",
    ),
    errorNotice,
  };
}

/** 历史详情只有过程，末页正文已在外部展示；借用它的开始时间给最后一段计时。 */
export function historyWorkParts(
  turn: Turn,
  blocks: Block[],
  offset: number,
  paged: boolean,
): TurnPart[] {
  const final = !paged && turn.delivery?.kind === "text" ? turn.delivery.block : undefined;
  const [expanded] = groupTurns([
    ...(turn.user && !offset ? [turn.user] : []),
    ...blocks,
    ...(final ? [final] : []),
    ...(turn.footer && !paged ? [turn.footer] : []),
  ]);
  if (!expanded) return [];
  return workParts(expanded).filter((part) => part.kind !== "text" || part.block !== final);
}

/** 本地便签不在服务端摘要里。先替换摘要，再恢复便签位置，最后与实时流一样切段。 */
export function expandAnnotatedTurn(turn: Turn, work: HistoryWork, expanded: Block[]): Turn {
  const blocks: Block[] = turn.user ? [turn.user] : [];
  const notes = [];
  for (const segment of turn.segments) {
    if (segment.kind === "note") notes.push(segment.block);
    else if (segment.kind === "history-work" && segment.block.work === work) {
      // 摘要内的旧尾注已被最终回复取代，不能让它把工作中的便签截成独立轮次。
      for (const block of expanded) if (block.kind !== "footer") blocks.push(block);
    } else if ("blocks" in segment) {
      for (const block of segment.blocks) blocks.push(block);
    } else blocks.push(segment.block);
  }
  if (turn.footer) blocks.push(turn.footer);
  return groupTurns(insertNotes(blocks, notes))[0];
}
