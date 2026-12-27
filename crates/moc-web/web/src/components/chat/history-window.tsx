import {
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { HistoryReadStatus } from "@/components/chat/history-content";
import { ThreadViewport } from "@/components/chat/thread-window";
import { PageHeights, prefetchRange, TURNS_PER_PAGE } from "@/lib/history-window";
import {
  entriesToBlocks,
  historyDiffs,
  reconcileJobBlocks,
  type SessionView,
} from "@/lib/transcript-model";
import { groupTurns, type Turn } from "@/lib/turn";
import { historyLatency, readHistoryView, useHistoryView } from "@/store/history-view";
import { FALLBACK_VIEWPORT_HEIGHT } from "@/store/thread-scroll";
import { useTranscript } from "@/store/transcript";

type HistoryIndex = NonNullable<SessionView["historyWindow"]>;
type Props = {
  sessionId: string;
  history: HistoryIndex;
  gap: number;
  origin: number;
  initialTop: number;
  render: (turn: Turn, first: boolean) => ReactNode;
};

// 每页只挂载少量完整轮次。页号乘固定步长即可直接定位，最后一页允许不足。
const pageTarget = ({ beforeId, count }: HistoryIndex, page: number) => ({
  kind: "turns" as const,
  before_id: beforeId,
  offset: page * TURNS_PER_PAGE,
  count: Math.min(TURNS_PER_PAGE, count - page * TURNS_PER_PAGE),
});

/** 历史正文离开视口就可释放，改动面板仍保留已读窗口的文件统计及补丁定位符。 */
function indexChanges(
  sessionId: string,
  beforeId: string,
  offset: number,
  blocks: SessionView["blocks"],
) {
  const view = useTranscript.getState().bySession[sessionId];
  if (view?.historyWindow?.beforeId !== beforeId) return;
  let changes = historyDiffs(blocks);
  if (changes.length === 0) return;
  let index = 0;
  let end = view.diffs.length;
  while (index < end) {
    const middle = Math.floor((index + end) / 2);
    if ((view.diffs[middle].historyOffset ?? Infinity) < offset) index = middle + 1;
    else end = middle;
  }
  if (view.diffs[index]?.historyOffset === offset) return;
  if (view.diffs.at(-1)?.historyOffset === undefined && view.diffs.length) {
    const known = new Set<string>();
    for (let i = view.diffs.length - 1; i >= 0 && view.diffs[i].historyOffset === undefined; i--) {
      known.add(view.diffs[i].toolCallId);
    }
    changes = changes.filter((change) => !known.has(change.toolCallId));
    if (!changes.length) return;
  }
  for (const change of changes) change.historyOffset = offset;
  useTranscript.getState().mutate(sessionId, (draft) => {
    draft.diffs.splice(index, 0, ...changes);
  });
}

function HistoryPage({
  sessionId,
  history,
  page,
  gap,
  render,
  measure,
  height,
}: Omit<Props, "origin" | "initialTop"> & {
  page: number;
  height: number;
  measure: (page: number, height: number) => void;
}) {
  const target = pageTarget(history, page);
  const result = useHistoryView(sessionId, target);
  const jobs = useTranscript((state) => state.bySession[sessionId]?.jobs);
  const content = useRef<HTMLDivElement>(null);
  const { payload } = result;
  const blocks = useMemo(() => {
    if (payload?.kind !== "turns") return;
    const prefix = `history:${payload.entries[0]?.id}:`;
    const items = entriesToBlocks(payload.entries, [], prefix, payload.chat);
    return reconcileJobBlocks(items, Object.values(jobs ?? {}));
  }, [payload, jobs]);
  const turns = useMemo(() => blocks && groupTurns(blocks), [blocks]);
  useEffect(() => {
    if (blocks) indexChanges(sessionId, history.beforeId, target.offset, blocks);
  }, [blocks, sessionId, history.beforeId, target.offset]);
  useLayoutEffect(() => {
    const node = content.current;
    if (!turns || !node) return;
    const update = () => {
      if (node.offsetHeight > 0) measure(page, node.offsetHeight + gap);
    };
    let frame: number | null = null;
    // ResizeObserver 回调内同步 setState 会触发 loop error 并迫使浏览器延后外层虚拟行测量。
    const schedule = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        update();
      });
    };
    const observer = new ResizeObserver(schedule);
    observer.observe(node);
    update();
    return () => {
      if (frame !== null) cancelAnimationFrame(frame);
      observer.disconnect();
    };
  }, [turns, page, measure, gap]);
  if (!turns) {
    return (
      <div style={{ height: height - gap }}>
        <HistoryReadStatus {...result} />
      </div>
    );
  }
  return (
    <div ref={content} className="flex flex-col" style={{ gap }}>
      {turns.map((turn, index) => render(turn, page === 0 && index === 0))}
    </div>
  );
}

/** 历史区在外层虚拟器中只占一行，实测高度与正文分开保存。 */
export function HistoryWindow({ sessionId, history, gap, origin, initialTop, render }: Props) {
  const viewport = useContext(ThreadViewport);
  if (!viewport) throw new Error("历史窗口缺少滚动容器");
  const [heights] = useState(() => {
    const cached = viewport.memory.history;
    if (cached?.beforeId === history.beforeId) return cached.heights;
    const stride = 240 + gap;
    const count = Math.ceil(history.count / TURNS_PER_PAGE);
    const last = stride * (history.count % TURNS_PER_PAGE || TURNS_PER_PAGE);
    if (cached && history.previousId === cached.beforeId && count >= cached.heights.count) {
      return cached.heights.extend(count, last);
    }
    return new PageHeights(count, stride * TURNS_PER_PAGE, last);
  });
  const [range, setRange] = useState<ReturnType<typeof prefetchRange>>();
  const [mountTop] = useState(initialTop);
  const refresh = useRef<() => void>(undefined);
  const adjustment = useRef(0);
  const [revision, resize] = useState(0);
  const measure = useCallback(
    (page: number, height: number) => {
      const root = viewport.scroller();
      if (!root) return;
      const y = root.scrollTop - origin + adjustment.current;
      const before = heights.total;
      const delta = heights.adjustAbove(page, height, y);
      if (before === heights.total) return;
      if (!viewport.atBottom()) adjustment.current += delta;
      resize((value) => value + 1);
    },
    [heights, origin, viewport],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: 行高变化可能令原来未挂载的下一页进入视口
  useLayoutEffect(() => {
    const root = viewport.scroller();
    if (root && adjustment.current) viewport.adjust(root.scrollTop + adjustment.current);
    adjustment.current = 0;
    refresh.current?.();
  }, [viewport, revision]);

  useLayoutEffect(() => {
    const root = viewport.scroller();
    if (!root) return;
    viewport.memory.history = { beforeId: history.beforeId, heights };
    let previous = mountTop;
    let time = performance.now();
    let velocity = 0;
    const sample = (top: number) => {
      const now = performance.now();
      const dy = top - previous;
      const height = root.clientHeight || FALLBACK_VIEWPORT_HEIGHT;
      if (dy !== 0) {
        // 拖动滚动条只预热落点，忽略跨越整个视口的瞬移速度。
        velocity = Math.abs(dy) > height ? 0 : dy / Math.max(8, now - time);
        previous = top;
        time = now;
      }
      const next = prefetchRange(heights, top - origin, height, velocity, historyLatency());
      setRange((old) =>
        old &&
        old.first === next.first &&
        old.last === next.last &&
        old.visible === next.visible &&
        old.through === next.through
          ? old
          : next,
      );
    };
    const update = () => sample(root.scrollTop);
    let frame: number | null = null;
    const schedule = () => {
      if (frame !== null) return;
      frame = requestAnimationFrame(() => {
        frame = null;
        update();
      });
    };
    refresh.current = update;
    const observer = new ResizeObserver(schedule);
    observer.observe(root);
    root.addEventListener("scroll", update, { passive: true });
    sample(mountTop);
    return () => {
      refresh.current = undefined;
      if (frame !== null) cancelAnimationFrame(frame);
      observer.disconnect();
      root.removeEventListener("scroll", update);
    };
  }, [heights, history.beforeId, origin, viewport, mountTop]);

  // 可见页由子组件优先请求，额外预取不挂载 Markdown，也不把页写入实时转写。
  useEffect(() => {
    if (!range) return;
    const interest = new AbortController();
    const load = (page: number) => {
      void readHistoryView(sessionId, pageTarget(history, page), interest.signal, true).catch(
        () => {
          // 预取失败时不弹窗，可见页挂载时按正常读取流程显示重试。
        },
      );
    };
    // 两侧都由近及远，向上滚动时不能先把额度用在最远的页上。
    for (let i = 2; range.visible - i >= range.first || range.through + i <= range.last; i++) {
      if (range.visible - i >= range.first) load(range.visible - i);
      if (range.through + i <= range.last) load(range.through + i);
    }
    return () => interest.abort();
  }, [range, sessionId, history]);

  const rows: ReactNode[] = [];
  if (range) {
    const first = Math.max(range.first, range.visible - 1);
    const last = Math.min(range.last, range.through + 1);
    for (let page = first; page <= last; page++) {
      rows.push(
        <div key={page} className="absolute left-0 w-full" style={{ top: heights.top(page) }}>
          <HistoryPage
            sessionId={sessionId}
            history={history}
            gap={gap}
            page={page}
            height={heights.size(page)}
            measure={measure}
            render={render}
          />
        </div>,
      );
    }
  }
  return (
    <div className="relative w-full" style={{ height: heights.total - gap }}>
      {rows}
    </div>
  );
}
