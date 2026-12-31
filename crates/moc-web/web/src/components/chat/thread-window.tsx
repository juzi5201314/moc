import {
  defaultRangeExtractor,
  observeElementOffset,
  useVirtualizer,
  type VirtualizerOptions,
} from "@tanstack/react-virtual";
import {
  createContext,
  Fragment,
  type Key,
  type ReactNode,
  useCallback,
  useContext,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ThreadWindowMemory } from "@/store/thread-scroll";

// 小组保留原生布局和短动效；长组的所有窗口共用对话区滚动容器。
const WINDOW_THRESHOLD = 16;
const OVERSCAN = 3;
const NEARBY_PX = 100;

export const ThreadViewport = createContext<{
  scroller: () => HTMLElement | null;
  content: () => HTMLElement | null;
  atBottom: () => boolean;
  adjust: (top: number) => void;
  /** 外层在 useLayoutEffect 同步写入 scrollTop 后主动通知嵌套窗口，避免首帧等下一帧 scroll 事件。 */
  subscribeSyncScroll?: (listener: () => void) => () => void;
  memory: ThreadWindowMemory;
} | null>(null);

export function useThreadRowState<T extends string | boolean | ReadonlySet<string>>(
  key: string,
  initial: T,
) {
  const values = useContext(ThreadViewport)?.memory.values;
  const readRow = () => ({ key, value: (values?.get(key) as T | undefined) ?? initial });
  const [row, setRow] = useState(readRow);
  // Working 与 Worked 复用同一行，切换状态键时要像重新挂载一样读取对应的手动选择。
  if (row.key !== key) setRow(readRow());
  const set = useCallback(
    (next: T) => {
      values?.set(key, next);
      setRow({ key, value: next });
    },
    [key, values],
  );
  return [row.value, set] as const;
}

type RowsProps<T> = {
  scope: string;
  items: readonly T[];
  rowKey: (item: T) => string;
  estimate?: (item: T) => number;
  /** 历史子调用以整页为窗口项，阈值和预渲染范围仍按行计。 */
  rowsPerItem?: number;
  gap?: number;
  render: (item: T, index: number) => ReactNode;
};

/** 只给长列表建立窗口，保留组的完整布局高度和原生 sticky 包含块。 */
export function ThreadWindow<T>(props: RowsProps<T>) {
  const viewport = useContext(ThreadViewport);
  if (viewport) return <WindowRows {...props} viewport={viewport} />;
  return props.items.map((item, index) => (
    <Fragment key={props.rowKey(item)}>{props.render(item, index)}</Fragment>
  ));
}

/**
 * 短列表按文档流布局（`display: contents` 不影响父级 flex 间距），长列表改为绝对定位的窗口行。
 * 两种形态共用同一层容器和按行键的包装层，实时追加跨过阈值时已有行不会重挂载。
 */
function WindowRows<T>({
  scope,
  items,
  rowKey,
  estimate,
  rowsPerItem = 1,
  gap = 0,
  render,
  viewport,
}: RowsProps<T> & { viewport: NonNullable<React.ContextType<typeof ThreadViewport>> }) {
  const windowed = items.length * rowsPerItem > WINDOW_THRESHOLD;
  const listRef = useRef<HTMLDivElement>(null);
  const [origin, setOrigin] = useState(0);
  const [near, setNear] = useState(true);
  const [focusKey, setFocusKey] = useState<Key | null>(null);
  // 当前行是否仍在文档流里；从文档流切入窗口的那一帧要先留住已有行，等虚拟器接上滚动容器。
  const inFlow = useRef(!windowed);
  const [, settle] = useState(0);
  const [measurements] = useState(() =>
    items.flatMap((item) => {
      const key = rowKey(item);
      const size = viewport.memory.sizes.get(`${scope}:${key}`);
      return size === undefined ? [] : [{ key, size, index: 0, start: 0, end: size, lane: 0 }];
    }),
  );
  const observeOffset = useCallback<
    VirtualizerOptions<HTMLElement, HTMLDivElement>["observeElementOffset"]
  >(
    (instance, notify) => {
      const scroller = instance.scrollElement;
      const list = listRef.current;
      if (!scroller || !list) return;
      let lastOrigin: number | undefined;
      let wasNear = true;
      let cachedOrigin: number | null = null;
      let cachedViewportHeight = 0;
      let cachedListHeight = 0;
      const measureGeometry = (top: number) => {
        const local =
          scroller.getBoundingClientRect().top +
          scroller.clientTop -
          list.getBoundingClientRect().top;
        cachedOrigin = Math.round(top - local);
        cachedViewportHeight = scroller.clientHeight;
        cachedListHeight = list.offsetHeight;
      };
      const update = (top: number, scrolling: boolean) => {
        // 滚屏帧内复用已测得的起点与高度，仅在初始挂载、尺寸变化、滚停或尚未布局时回读 DOM，消除逐帧强制回流。
        if (
          !scrolling ||
          cachedOrigin === null ||
          cachedViewportHeight === 0 ||
          cachedListHeight === 0
        ) {
          measureGeometry(top);
        }
        const nextOrigin = cachedOrigin ?? 0;
        const local = top - nextOrigin;
        const isNear =
          local + cachedViewportHeight >= -NEARBY_PX && local <= cachedListHeight + NEARBY_PX;
        if (nextOrigin !== lastOrigin) {
          lastOrigin = nextOrigin;
          setOrigin(nextOrigin);
        }
        if (isNear !== wasNear) {
          setNear(isNear);
        }
        // 持续位于视口之外时跳过虚拟器范围重算，减少多层嵌套窗口滚屏开销。
        if (isNear || wasNear) {
          notify(top, scrolling);
        }
        wasNear = isNear;
      };
      const unobserve = observeElementOffset(instance, update);
      const unsubSync = viewport.subscribeSyncScroll?.(() => {
        measureGeometry(scroller.scrollTop);
        update(scroller.scrollTop, false);
      });
      let resizeFrame: number | null = null;
      const scheduleResize = () => {
        if (resizeFrame !== null) return;
        resizeFrame = requestAnimationFrame(() => {
          resizeFrame = null;
          measureGeometry(scroller.scrollTop);
          update(scroller.scrollTop, instance.isScrolling);
        });
      };
      const resize = new ResizeObserver(scheduleResize);
      resize.observe(list);
      resize.observe(scroller);
      const content = viewport.content();
      if (content) resize.observe(content);
      update(scroller.scrollTop, false);
      return () => {
        if (resizeFrame !== null) cancelAnimationFrame(resizeFrame);
        unsubSync?.();
        unobserve?.();
        resize.disconnect();
      };
    },
    [viewport],
  );
  const focusIndex = useMemo(
    () => (focusKey === null ? -1 : items.findIndex((item) => rowKey(item) === focusKey)),
    [focusKey, items, rowKey],
  );
  const rangeExtractor = useCallback<
    NonNullable<VirtualizerOptions<HTMLElement, HTMLDivElement>["rangeExtractor"]>
  >(
    (range) => {
      const indexes = defaultRangeExtractor(range);
      return focusIndex < 0 || indexes.includes(focusIndex)
        ? indexes
        : [...indexes, focusIndex].sort((a, b) => a - b);
    },
    [focusIndex],
  );
  const getItemKey = useCallback((index: number) => rowKey(items[index]), [items, rowKey]);
  const estimateSize = useCallback(
    (index: number) => estimate?.(items[index]) ?? 28,
    [estimate, items],
  );

  const virtualizer = useVirtualizer<HTMLElement, HTMLDivElement>({
    enabled: windowed,
    count: items.length,
    getScrollElement: viewport.scroller,
    getItemKey,
    estimateSize,
    initialMeasurementsCache: measurements,
    overscan: Math.ceil(OVERSCAN / rowsPerItem),
    scrollMargin: origin,
    gap,
    indexAttribute: "data-activity-index",
    observeElementOffset: observeOffset,
    useFlushSync: false,
    // 初始化、销毁和尺寸补偿共用同一个 API；只有实际补偿可以改变主滚动区的位置。
    scrollToFn: (offset, { adjustments }) => {
      if (adjustments) viewport.adjust(offset + adjustments);
    },
    rangeExtractor,
  });
  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = (item, _delta, instance) => {
    const offset = instance.scrollOffset ?? 0;
    // 视口顶缘在哪一组，就由该组补偿组内变化；整个组在上方时交给外层虚拟行。
    return offset < origin + instance.getTotalSize() && item.end <= offset && !viewport.atBottom();
  };
  useLayoutEffect(
    () => () => {
      for (const { key, size } of virtualizer.takeSnapshot()) {
        viewport.memory.sizes.set(`${scope}:${key}`, size);
      }
    },
    [virtualizer, scope, viewport.memory],
  );

  // 聚焦工具行时保留该行；事件委托不让布局容器本身成为焦点。
  useLayoutEffect(() => {
    const list = listRef.current;
    if (!list) return;
    const enter = (event: FocusEvent) => {
      let row = event.target as HTMLElement | null;
      while (row && row.parentElement !== list) row = row.parentElement;
      if (row) setFocusKey(getItemKey(Number(row.dataset.activityIndex)));
    };
    const leave = (event: FocusEvent) => {
      if (!list.contains(event.relatedTarget as Node | null)) setFocusKey(null);
    };
    list.addEventListener("focusin", enter);
    list.addEventListener("focusout", leave);
    return () => {
      list.removeEventListener("focusin", enter);
      list.removeEventListener("focusout", leave);
    };
  }, [getItemKey]);

  const ready = windowed && virtualizer.scrollElement !== null;
  const mode = !windowed ? "flow" : ready ? "window" : inFlow.current ? "bridge" : "pending";
  useLayoutEffect(() => {
    inFlow.current = mode === "flow" || mode === "bridge";
    // 虚拟器在本次提交的布局副作用里接上容器，但范围未变时不会通知；接上后主动再渲染一次收起过渡行。
    if (mode === "bridge" && virtualizer.scrollElement !== null) settle((n) => n + 1);
  });
  const rows: { key: Key; index: number; top?: number }[] =
    mode === "window"
      ? near || focusKey !== null
        ? virtualizer
            .getVirtualItems()
            .map((row) => ({ key: row.key, index: row.index, top: row.start - origin }))
        : []
      : mode === "pending"
        ? []
        : items.map((item, index) => ({ key: rowKey(item), index }));

  return (
    <div
      ref={listRef}
      className={mode === "flow" ? "contents" : "relative w-full"}
      style={mode === "flow" ? undefined : { height: virtualizer.getTotalSize() }}
    >
      {rows.map((row) => (
        <div
          key={row.key}
          ref={mode === "window" ? virtualizer.measureElement : undefined}
          data-activity-index={row.index}
          data-thread-item={`${scope}:${row.key}`}
          className={mode === "window" ? "absolute left-0 w-full" : "contents"}
          style={row.top === undefined ? undefined : { top: row.top }}
        >
          {render(items[row.index], row.index)}
        </div>
      ))}
    </div>
  );
}
