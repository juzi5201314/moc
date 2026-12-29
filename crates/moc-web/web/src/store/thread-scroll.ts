// 按会话（区分主视图与侧栏紧凑视图）记忆对话转写流的滚动位置与虚拟器实测行高快照。
// 与 Zustand store 分开，避免 Immer 代理或触发无关重渲染；会话被 drop 时同步清理。

import type { VirtualItem } from "@tanstack/react-virtual";
import type { PageHeights } from "@/lib/history-window";

export type ThreadScrollSnapshot = {
  /** 离开时是否处于贴底跟随态。 */
  atBottom: boolean;
  /** 离开时的滚动偏移（px）。 */
  offset: number;
  /** 非贴底离开时，视口顶部所在行的稳定 key 与行内偏移。 */
  anchorKey?: string;
  anchorDelta?: number;
  /** 离开时的滚动容器视口高度（px），用于重挂贴底时更准确地预估首帧偏移。 */
  viewportHeight: number;
  /** @tanstack/react-virtual 导出的已测量行高快照。 */
  measurements: VirtualItem[];
};

export type LayoutRow = { key: string; estimate: number };

export type ThreadLayoutMetrics = {
  gap: number;
  paddingStart: number;
  paddingEnd: number;
};

/** 尚未拿到真实容器高度时的默认视口高度，与虚拟器 observeElementRect 默认值一致。 */
export const FALLBACK_VIEWPORT_HEIGHT = 640;

const snapshots = new Map<string, ThreadScrollSnapshot>();

/** 展开态和已测活动行高度按同一个线程槽保存，滚出视口不视为收起。 */
export type ThreadWindowMemory = {
  history?: { beforeId: string; heights: PageHeights };
  values: Map<string, boolean | string | ReadonlySet<string>>;
  sizes: Map<string, number>;
  /** 仅在对应视口挂载期间接收本端发送请求。 */
  followLatest?: () => void;
};
const windows = new Map<string, ThreadWindowMemory>();

export function threadWindowMemory(sessionId: string, compact: boolean): ThreadWindowMemory {
  const key = slotKey(sessionId, compact);
  let memory = windows.get(key);
  if (!memory) {
    memory = { values: new Map(), sizes: new Map() };
    windows.set(key, memory);
  }
  return memory;
}

export function resetThreadDetail(kind: "tools" | "thinking") {
  for (const { values, sizes } of windows.values()) {
    for (const key of values.keys()) if (key.startsWith(`${kind}:`)) values.delete(key);
    sizes.clear();
  }
}

/** 块 ID 被重建的快照分配给别的内容时，按 ID 记下的展开态和行高都会错位；原地清空以免已挂载的视口继续持有旧表。 */
export function resetThreadWindows(sessionId: string): void {
  for (const compact of [false, true]) {
    const memory = windows.get(slotKey(sessionId, compact));
    memory?.values.clear();
    memory?.sizes.clear();
    if (memory) memory.history = undefined;
  }
}

function slotKey(sessionId: string, compact: boolean): string {
  return `${sessionId}:${compact ? "compact" : "full"}`;
}

/** 本端主动发送时恢复对应视口的跟随；未挂载时让下次进入直接显示末尾。 */
export function requestThreadFollow(sessionId: string, compact = false): void {
  const key = slotKey(sessionId, compact);
  const snapshot = snapshots.get(key);
  if (snapshot && !snapshot.atBottom) snapshots.set(key, { ...snapshot, atBottom: true });
  windows.get(key)?.followLatest?.();
}

export function getThreadScroll(
  sessionId: string,
  compact: boolean,
): ThreadScrollSnapshot | undefined {
  return snapshots.get(slotKey(sessionId, compact));
}

export function saveThreadScroll(
  sessionId: string,
  compact: boolean,
  snapshot: ThreadScrollSnapshot,
): void {
  snapshots.set(slotKey(sessionId, compact), snapshot);
}

export function clearThreadScroll(sessionId: string): void {
  snapshots.delete(slotKey(sessionId, false));
  snapshots.delete(slotKey(sessionId, true));
  windows.delete(slotKey(sessionId, false));
  windows.delete(slotKey(sessionId, true));
}

/**
 * 计算会话挂载时的虚拟器首帧滚动偏移：
 * - 上次离开时停在中间阅读：优先用 anchorKey + anchorDelta 在当前行序列还原，
 *   应对离开期间顶部 prepend 旧历史或底部追加新轮次；锚点消失时回退并夹紧 offset。
 * - 首次打开或离开时贴底：直接计算估算底部偏移，让虚拟器首帧即挂载末尾行，
 *   避免先渲染顶部第 0 行并误触发 LoadOlder。
 */
export function resolveInitialScrollOffset(
  rows: readonly LayoutRow[],
  snapshot: ThreadScrollSnapshot | undefined,
  metrics: ThreadLayoutMetrics,
): number {
  if (rows.length === 0) return 0;

  let sizeByKey: Map<string, number> | undefined;
  if (snapshot && snapshot.measurements.length > 0) {
    sizeByKey = new Map();
    for (const item of snapshot.measurements) {
      sizeByKey.set(String(item.key), item.size);
    }
  }

  const targetAnchorKey = snapshot && !snapshot.atBottom ? snapshot.anchorKey : undefined;
  let anchorStart: number | undefined;
  let cursor = metrics.paddingStart;

  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    if (targetAnchorKey !== undefined && row.key === targetAnchorKey) {
      anchorStart = cursor;
    }
    const size = sizeByKey?.get(row.key) ?? row.estimate;
    cursor += size + (i < rows.length - 1 ? metrics.gap : 0);
  }

  const totalSize = cursor + metrics.paddingEnd;
  const viewport =
    snapshot && snapshot.viewportHeight > 0 ? snapshot.viewportHeight : FALLBACK_VIEWPORT_HEIGHT;
  const maxOffset = Math.max(0, totalSize - viewport);

  if (snapshot && !snapshot.atBottom) {
    if (anchorStart !== undefined) {
      return Math.max(0, anchorStart + (snapshot.anchorDelta ?? 0));
    }
    return Math.max(0, Math.min(snapshot.offset, maxOffset));
  }

  return maxOffset;
}
