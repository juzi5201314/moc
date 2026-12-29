// 轮次派生索引：列表只订阅 ID 顺序，各行只接收自身变化，避免增量广播到全部历史行。
// 键为前端 nextId 生成的唯一块 ID，不是历史日志里可能重复的 entryId。
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { resolveLiveFocus } from "@/lib/live-focus";
import type { Block } from "@/lib/transcript-model";
import { createTurnGrouper, type Turn, type TurnGrouper } from "@/lib/turn";
import { type LiveTurnRailItem, sameLiveRailItem, summarizeLiveUserTurn } from "@/lib/turn-rail";
import type { TurnPart } from "@/lib/turn-timeline";
import { useTranscript } from "./transcript";

const IDS = Symbol("turn-ids");
const LAST_DIALOGUE = Symbol("last-dialogue-turn");
const RAIL = Symbol("turn-rail");
const EMPTY_IDS: readonly string[] = [];
const EMPTY_RAIL: readonly LiveTurnRailItem[] = [];
type Listener = () => void;
type Index = {
  blocks: Block[];
  group: TurnGrouper;
  turns: Turn[];
  byId: Map<string, Turn>;
  lastDialogueId?: string;
  /** 与 `turns` 一一对齐的每轮刻度项缓存，避免流式输出时每帧全量扫描历史轮次。 */
  railByTurn: (LiveTurnRailItem | null)[];
  rail: readonly LiveTurnRailItem[];
};
const indexes = new Map<string, Index>();
const listeners = new Map<
  string,
  Map<string | typeof IDS | typeof LAST_DIALOGUE | typeof RAIL, Set<Listener>>
>();

function compactRail(slots: readonly (LiveTurnRailItem | null)[]): readonly LiveTurnRailItem[] {
  let out: LiveTurnRailItem[] | null = null;
  for (let i = 0; i < slots.length; i++) {
    const item = slots[i];
    if (!item) continue;
    if (!out) out = [];
    out.push(item);
  }
  return out ?? EMPTY_RAIL;
}

/** 增量维护实时刻度项：仅重算 `[from, newEnd)` 变更轮次，流式期其余历史轮次零遍历。 */
function updateLiveRail(
  index: Index,
  beforeLen: number,
  next: readonly Turn[],
  from: number,
  oldEnd: number,
  newEnd: number,
): void {
  const prevSlots = index.railByTurn;
  if (beforeLen === next.length && oldEnd === newEnd) {
    let changed = false;
    for (let i = from; i < newEnd; i++) {
      const prevItem = prevSlots[i];
      const nextItem = summarizeLiveUserTurn(next[i]);
      if (
        (prevItem === null && nextItem === null) ||
        (prevItem !== null && nextItem !== null && sameLiveRailItem(prevItem, nextItem))
      ) {
        continue;
      }
      prevSlots[i] = nextItem;
      changed = true;
    }
    if (!changed) return;
    index.rail = compactRail(prevSlots);
    return;
  }

  const nextSlots: (LiveTurnRailItem | null)[] = new Array(next.length);
  for (let i = 0; i < from; i++) nextSlots[i] = prevSlots[i];
  for (let i = from; i < newEnd; i++) nextSlots[i] = summarizeLiveUserTurn(next[i]);
  const tailLen = beforeLen - oldEnd;
  for (let k = 0; k < tailLen; k++) nextSlots[newEnd + k] = prevSlots[oldEnd + k];
  index.railByTurn = nextSlots;

  const nextRail = compactRail(nextSlots);
  const prevRail = index.rail;
  if (
    nextRail.length === prevRail.length &&
    nextRail.every((item, i) => item === prevRail[i] || sameLiveRailItem(item, prevRail[i]))
  ) {
    return;
  }
  index.rail = nextRail;
}

function findLastDialogueId(turns: readonly Turn[]): string | undefined {
  for (let i = turns.length - 1; i >= 0; i--) {
    if (!turns[i].note) return turns[i].id;
  }
  return undefined;
}

function update(index: Index, blocks: Block[]): Set<string> {
  const changed = new Set<string>();
  if (index.blocks === blocks) return changed;
  const before = index.turns;
  const next = index.group(blocks);
  index.blocks = blocks;
  if (before === next) return changed;
  const from = index.group.changedIndex;
  // 历史前插后，完整轮次只是整体后移，不移除再注册其索引和订阅。
  let oldEnd = before.length;
  let newEnd = next.length;
  while (oldEnd > from && newEnd > from && before[oldEnd - 1] === next[newEnd - 1]) {
    oldEnd--;
    newEnd--;
  }
  for (let i = from; i < oldEnd; i++) {
    if (before[i].id !== next[i]?.id) {
      index.byId.delete(before[i].id);
      changed.add(before[i].id);
    }
  }
  for (let i = from; i < newEnd; i++) {
    if (index.byId.get(next[i].id) !== next[i]) {
      index.byId.set(next[i].id, next[i]);
      changed.add(next[i].id);
    }
  }
  index.turns = next;
  index.lastDialogueId = findLastDialogueId(next);
  updateLiveRail(index, before.length, next, from, oldEnd, newEnd);
  return changed;
}

function createIndex(): Index {
  return {
    blocks: [],
    group: createTurnGrouper(),
    turns: [],
    byId: new Map(),
    railByTurn: [],
    rail: EMPTY_RAIL,
  };
}

function getIndex(sessionId: string): Index | undefined {
  const view = useTranscript.getState().bySession[sessionId];
  if (!view) return undefined;
  let index = indexes.get(sessionId);
  if (!index) {
    index = createIndex();
    indexes.set(sessionId, index);
  }
  if (index.blocks !== view.blocks) update(index, view.blocks);
  return index;
}

function subscribe(
  sessionId: string,
  key: string | typeof IDS | typeof LAST_DIALOGUE | typeof RAIL,
  listener: Listener,
): () => void {
  let channels = listeners.get(sessionId);
  if (!channels) {
    channels = new Map();
    listeners.set(sessionId, channels);
  }
  let channel = channels.get(key);
  if (!channel) {
    channel = new Set();
    channels.set(key, channel);
  }
  channel.add(listener);
  return () => {
    channel.delete(listener);
    if (!channel.size) channels.delete(key);
    if (!channels.size) {
      listeners.delete(sessionId);
      indexes.delete(sessionId);
    }
  };
}

// 模块加载时先注册派生更新，再由 React 挂载行订阅；通知时 store 已完成提交。
useTranscript.subscribe((state, previous) => {
  // 被放弃的 React 预渲染也不能永久保留旧的块数组。
  for (const sessionId of indexes.keys()) {
    if (!listeners.has(sessionId)) indexes.delete(sessionId);
  }
  for (const [sessionId, channels] of listeners) {
    const blocks = state.bySession[sessionId]?.blocks;
    if (blocks === previous.bySession[sessionId]?.blocks) continue;
    if (!blocks) {
      indexes.delete(sessionId);
      for (const channel of channels.values()) for (const notify of channel) notify();
      continue;
    }
    const index = indexes.get(sessionId) ?? createIndex();
    const beforeIds = index.group.ids;
    const beforeLastDialogue = index.lastDialogueId;
    const beforeRail = index.rail;
    const changed = update(index, blocks);
    indexes.set(sessionId, index);
    if (beforeIds !== index.group.ids) {
      for (const notify of channels.get(IDS) ?? []) notify();
    }
    if (beforeLastDialogue !== index.lastDialogueId) {
      for (const notify of channels.get(LAST_DIALOGUE) ?? []) notify();
    }
    if (beforeRail !== index.rail) {
      for (const notify of channels.get(RAIL) ?? []) notify();
    }
    for (const turnId of changed) {
      for (const notify of channels.get(turnId) ?? []) notify();
    }
  }
});

export function useTurnIds(sessionId: string): readonly string[] {
  return useSyncExternalStore(
    useCallback((notify) => subscribe(sessionId, IDS, notify), [sessionId]),
    useCallback(() => getIndex(sessionId)?.group.ids ?? EMPTY_IDS, [sessionId]),
  );
}

/** 最后一个非纯 Note 对话轮次 ID，保证查看 `/debuginfo` 或 `/session` 不影响末轮重试与免确认回退。 */
export function useLastDialogueTurnId(sessionId: string): string | undefined {
  return useSyncExternalStore(
    useCallback((notify) => subscribe(sessionId, LAST_DIALOGUE, notify), [sessionId]),
    useCallback(() => getIndex(sessionId)?.lastDialogueId, [sessionId]),
  );
}

export function useTurn(sessionId: string, turnId: string): Turn | undefined {
  return useSyncExternalStore(
    useCallback((notify) => subscribe(sessionId, turnId, notify), [sessionId, turnId]),
    useCallback(() => getIndex(sessionId)?.byId.get(turnId), [sessionId, turnId]),
  );
}

/** 对话和审查共用当前工作段标题，重试、排队等状态取自实际执行会话。 */
export function useLiveFocus(sessionId: string, part: TurnPart | undefined) {
  const mcpConnecting = useTranscript((state) => state.bySession[sessionId]?.live?.mcpConnecting);
  const retryWait = useTranscript((state) => state.bySession[sessionId]?.live?.retryWait);
  const providerWait = useTranscript((state) => state.bySession[sessionId]?.live?.providerWait);
  const blocks = part?.kind === "work" ? part.blocks : undefined;
  const replying = part?.kind === "text";
  return useMemo(
    () => resolveLiveFocus(blocks ?? [], { mcpConnecting, replying, retryWait, providerWait }),
    [blocks, mcpConnecting, replying, retryWait, providerWait],
  );
}

export function getTurn(sessionId: string, turnId: string): Turn | undefined {
  return getIndex(sessionId)?.byId.get(turnId);
}

/** 当前实时窗口内用户消息轮的摘要列表；流式输出超出预览长度后保持引用稳定，避免无谓重绘。 */
export function useLiveUserTurns(sessionId: string): readonly LiveTurnRailItem[] {
  return useSyncExternalStore(
    useCallback((notify) => subscribe(sessionId, RAIL, notify), [sessionId]),
    useCallback(() => getIndex(sessionId)?.rail ?? EMPTY_RAIL, [sessionId]),
  );
}
