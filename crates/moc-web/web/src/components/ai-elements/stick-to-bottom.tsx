// 自研贴底滚动容器，替代 `use-stick-to-bottom` 以消除三个前端性能瓶颈：
// 1. 写入 `scrollTop` 不再调用 `getComputedStyle`（消除 144Hz 强制同步回流）；
// 2. 滚轮事件仅在中间祖先确实存在纵向溢出时才检测其 `overflow-y`，常规元素零 `getComputedStyle`；
// 3. 单 rAF 弹簧循环无逐帧 Promise 分配、触底即停（无 350ms 空转尾焰），且在窗口失焦/后台时立即停帧。

import {
  type ComponentPropsWithoutRef,
  createContext,
  type ReactNode,
  type Ref,
  type RefObject,
  useCallback,
  useContext,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import { isWindowActive, subscribeWindowActivity } from "@/lib/window-activity";

export type SpringAnimation = {
  damping?: number;
  stiffness?: number;
  mass?: number;
};

export type Animation = "instant" | "smooth" | SpringAnimation;

export type ScrollToBottomOptions =
  | Animation
  | {
      animation?: Animation;
      ignoreEscapes?: boolean;
      preserveScrollPosition?: boolean;
    };

export type StickToBottomRef<T extends HTMLElement = HTMLElement> = ((
  instance: T | null,
) => void) & {
  current: T | null;
};

export type StickToBottomState = {
  isAtBottom: boolean;
  escapedFromLock: boolean;
  ignoreScrollToTop?: number;
  resizeDifference: number;
  scrollTop: number;
  readonly targetScrollTop: number;
  readonly scrollDifference: number;
  readonly isNearBottom: boolean;
};

export type StickToBottomContext = {
  scrollRef: StickToBottomRef<HTMLDivElement>;
  contentRef: StickToBottomRef<HTMLDivElement>;
  scrollToBottom: (options?: ScrollToBottomOptions) => Promise<boolean>;
  stopScroll: () => void;
  isAtBottom: boolean;
  escapedFromLock: boolean;
  state: StickToBottomState;
};

type ResolvedSpring = {
  readonly damping: number;
  readonly stiffness: number;
  readonly mass: number;
};

const DEFAULT_SPRING: ResolvedSpring = Object.freeze({
  damping: 0.7,
  stiffness: 0.05,
  mass: 1.25,
});

const STICK_TO_BOTTOM_OFFSET_PX = 70;
const SIXTY_FPS_INTERVAL_MS = 1000 / 60;
const SNAP_EPSILON_PX = 0.5;

// 全局按需 ref-count 跟踪鼠标按下，避免无实例挂载时残留文档监听器。
let pointerUsers = 0;
let mouseDown = false;
const onMouseDown = () => {
  mouseDown = true;
};
const onMouseUp = () => {
  mouseDown = false;
};

function acquirePointerTracking(): () => void {
  if (typeof document === "undefined") return () => {};
  if (pointerUsers === 0) {
    document.addEventListener("mousedown", onMouseDown, { passive: true });
    document.addEventListener("mouseup", onMouseUp, { passive: true });
    document.addEventListener("click", onMouseUp, { passive: true });
  }
  pointerUsers += 1;
  return () => {
    pointerUsers -= 1;
    if (pointerUsers === 0) {
      document.removeEventListener("mousedown", onMouseDown);
      document.removeEventListener("mouseup", onMouseUp);
      document.removeEventListener("click", onMouseUp);
      mouseDown = false;
    }
  };
}

type NormalizedScrollOptions = {
  animation?: Animation;
  ignoreEscapes?: boolean;
  preserveScrollPosition?: boolean;
};

function isSpringAnimation(raw: ScrollToBottomOptions): raw is SpringAnimation {
  return (
    typeof raw === "object" &&
    raw !== null &&
    ("damping" in raw || "stiffness" in raw || "mass" in raw)
  );
}

function normalizeScrollOptions(raw: ScrollToBottomOptions): NormalizedScrollOptions {
  if (typeof raw === "string") return { animation: raw };
  if (isSpringAnimation(raw)) return { animation: raw };
  return raw;
}

function resolveAnimation(
  base: SpringAnimation,
  override?: Animation,
): "instant" | ResolvedSpring {
  if (override === "instant") return "instant";
  if (override && typeof override === "object") {
    return {
      damping: override.damping ?? base.damping ?? DEFAULT_SPRING.damping,
      stiffness: override.stiffness ?? base.stiffness ?? DEFAULT_SPRING.stiffness,
      mass: override.mass ?? base.mass ?? DEFAULT_SPRING.mass,
    };
  }
  return {
    damping: base.damping ?? DEFAULT_SPRING.damping,
    stiffness: base.stiffness ?? DEFAULT_SPRING.stiffness,
    mass: base.mass ?? DEFAULT_SPRING.mass,
  };
}

function useCallbackRef<T extends HTMLElement>(
  onChange: (node: T | null) => void,
): StickToBottomRef<T> {
  const onChangeRef = useRef(onChange);
  onChangeRef.current = onChange;

  return useMemo(() => {
    const fn = ((node: T | null) => {
      if (fn.current === node) return;
      const previous = fn.current;
      fn.current = node;
      if (previous !== null && node !== null) onChangeRef.current(null);
      onChangeRef.current(node);
    }) as StickToBottomRef<T>;
    fn.current = null;
    return fn;
  }, []);
}

export type StickToBottomOptions = {
  initial?: Animation | false;
  resize?: Animation;
  damping?: number;
  stiffness?: number;
  mass?: number;
};

type ActiveSpring = {
  behavior: ResolvedSpring;
  ignoreEscapes: boolean;
  rafId: number | null;
  velocity: number;
  accumulated: number;
  lastTick?: number;
  promise: Promise<boolean>;
  resolve: (reached: boolean) => void;
};

function useStickToBottom(options: StickToBottomOptions): StickToBottomContext {
  const [escapedFromLock, updateEscapedFromLock] = useState(false);
  const [isAtBottom, updateIsAtBottom] = useState(options.initial !== false);
  const [isNearBottom, updateIsNearBottom] = useState(false);

  const optionsRef = useRef(options);
  optionsRef.current = options;

  const scrollElRef = useRef<HTMLDivElement | null>(null);
  const contentElRef = useRef<HTMLDivElement | null>(null);
  const springRef = useRef<ActiveSpring | null>(null);
  const lastScrollTopRef = useRef<number | undefined>(undefined);
  // 由 ResizeObserver 与显式滚动路径维护的最大可滚动距离缓存，避免 scroll 事件回调内实时读 scrollHeight/clientHeight 触发强制样式重算。
  const cachedTargetScrollTopRef = useRef<number | null>(null);
  const scrollCheckTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const resizeResetRafRef = useRef<number | null>(null);
  const resizeResetTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const resizeObserverRef = useRef<ResizeObserver | null>(null);

  const cancelSpring = useCallback((reached = false) => {
    const active = springRef.current;
    if (!active) return;
    if (active.rafId !== null) cancelAnimationFrame(active.rafId);
    springRef.current = null;
    active.resolve(reached);
  }, []);

  const isSelecting = useCallback((): boolean => {
    if (!mouseDown || typeof window === "undefined") return false;
    const scrollEl = scrollElRef.current;
    if (!scrollEl) return false;
    const selection = window.getSelection();
    if (!selection || selection.rangeCount === 0) return false;
    const ancestor = selection.getRangeAt(0).commonAncestorContainer;
    return ancestor.contains(scrollEl) || scrollEl.contains(ancestor);
  }, []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: state 对象引用稳定，仅在首次初始化创建
  const state = useMemo<StickToBottomState>(() => {
    const obj: StickToBottomState = {
      isAtBottom: options.initial !== false,
      escapedFromLock: false,
      ignoreScrollToTop: undefined,
      resizeDifference: 0,
      get scrollTop() {
        return scrollElRef.current?.scrollTop ?? 0;
      },
      set scrollTop(value: number) {
        const el = scrollElRef.current;
        if (!el) return;
        // 滚动容器保持原生 scroll-behavior: auto，直接赋值避免 144Hz getComputedStyle 强制同步布局。
        el.scrollTop = value;
        obj.ignoreScrollToTop = el.scrollTop;
      },
      get targetScrollTop() {
        const el = scrollElRef.current;
        if (!el) return 0;
        return Math.max(0, el.scrollHeight - el.clientHeight);
      },
      get scrollDifference() {
        return this.targetScrollTop - this.scrollTop;
      },
      get isNearBottom() {
        return this.scrollDifference <= STICK_TO_BOTTOM_OFFSET_PX;
      },
    };
    return obj;
  }, []);

  const setIsAtBottom = useCallback(
    (next: boolean) => {
      state.isAtBottom = next;
      updateIsAtBottom(next);
    },
    [state],
  );

  const setEscapedFromLock = useCallback(
    (next: boolean) => {
      state.escapedFromLock = next;
      updateEscapedFromLock(next);
    },
    [state],
  );

  const stopScroll = useCallback(() => {
    cancelSpring(false);
    setEscapedFromLock(true);
    setIsAtBottom(false);
  }, [cancelSpring, setEscapedFromLock, setIsAtBottom]);

  const startSpring = useCallback(
    (behavior: ResolvedSpring, ignoreEscapes: boolean): Promise<boolean> => {
      const existing = springRef.current;
      if (existing) {
        existing.behavior = behavior;
        existing.ignoreEscapes = ignoreEscapes;
        return existing.promise;
      }

      let resolvePromise!: (reached: boolean) => void;
      const promise = new Promise<boolean>((resolve) => {
        resolvePromise = resolve;
      });
      const active: ActiveSpring = {
        behavior,
        ignoreEscapes,
        rafId: null,
        velocity: 0,
        accumulated: 0,
        lastTick: undefined,
        promise,
        resolve: resolvePromise,
      };
      springRef.current = active;

      const step = () => {
        active.rafId = null;
        if (springRef.current !== active) return;
        const el = scrollElRef.current;
        if (!el || !state.isAtBottom || state.escapedFromLock || !isWindowActive()) {
          cancelSpring(false);
          return;
        }
        if (isSelecting()) {
          active.lastTick = undefined;
          active.rafId = requestAnimationFrame(step);
          return;
        }

        // 先统一读布局量，再执行单次写，避免单帧内读写交错。
        const currentTop = el.scrollTop;
        const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
        cachedTargetScrollTopRef.current = maxScroll;
        const diff = maxScroll - currentTop;

        if (diff <= SNAP_EPSILON_PX) {
          if (diff > 0) state.scrollTop = maxScroll;
          cancelSpring(true);
          return;
        }

        const tick = performance.now();
        const rawDelta =
          active.lastTick === undefined ? 1 : (tick - active.lastTick) / SIXTY_FPS_INTERVAL_MS;
        const tickDelta = Math.min(Math.max(rawDelta, 0), 4);
        active.lastTick = tick;

        const { damping, stiffness, mass } = active.behavior;
        active.velocity = (damping * active.velocity + stiffness * diff) / mass;
        active.accumulated += active.velocity * tickDelta;

        if (active.accumulated >= SNAP_EPSILON_PX) {
          const nextTop = Math.min(maxScroll, currentTop + active.accumulated);
          state.scrollTop = nextTop;
          active.accumulated = 0;
        } else if (diff <= 1.5 && active.velocity < 0.2) {
          state.scrollTop = maxScroll;
          cancelSpring(true);
          return;
        }

        active.rafId = requestAnimationFrame(step);
      };

      active.rafId = requestAnimationFrame(step);
      return promise;
    },
    [cancelSpring, isSelecting, state],
  );

  const scrollToBottom = useCallback(
    (rawOptions: ScrollToBottomOptions = {}): Promise<boolean> => {
      const opts = normalizeScrollOptions(rawOptions);
      if (!opts.preserveScrollPosition) {
        // 主动回到底部优先于上一条上翻事件尚未完成的判断。
        if (scrollCheckTimerRef.current !== undefined) {
          clearTimeout(scrollCheckTimerRef.current);
          scrollCheckTimerRef.current = undefined;
        }
        setEscapedFromLock(false);
        setIsAtBottom(true);
      }
      if (!state.isAtBottom || state.escapedFromLock) {
        return Promise.resolve(false);
      }

      const behavior = resolveAnimation(optionsRef.current, opts.animation);
      const el = scrollElRef.current;
      if (!el) return Promise.resolve(false);

      // 非活跃窗口（隐藏或失焦）禁止起弹簧 rAF：隐藏时完全跳过写入，失焦可见时单次直达底部。
      if (behavior === "instant" || !isWindowActive()) {
        cancelSpring(true);
        if (typeof document !== "undefined" && document.hidden) {
          return Promise.resolve(true);
        }
        const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
        cachedTargetScrollTopRef.current = maxScroll;
        if (el.clientHeight > 0 && maxScroll > el.scrollTop) {
          state.scrollTop = maxScroll;
        }
        return Promise.resolve(true);
      }

      return startSpring(behavior, Boolean(opts.ignoreEscapes));
    },
    [cancelSpring, setEscapedFromLock, setIsAtBottom, startSpring, state],
  );

  const handleScroll = useCallback(
    (event: Event) => {
      const el = scrollElRef.current;
      if (!el || event.target !== el) return;

      const scrollTop = el.scrollTop;
      const ignoreScrollToTop = state.ignoreScrollToTop;
      let lastScrollTop = lastScrollTopRef.current ?? scrollTop;
      lastScrollTopRef.current = scrollTop;
      state.ignoreScrollToTop = undefined;

      if (ignoreScrollToTop !== undefined && ignoreScrollToTop > scrollTop) {
        lastScrollTop = ignoreScrollToTop;
      }

      const targetScrollTop = cachedTargetScrollTopRef.current ?? state.targetScrollTop;
      const remaining = targetScrollTop - scrollTop;
      const nearBottom = remaining <= STICK_TO_BOTTOM_OFFSET_PX;
      updateIsNearBottom(nearBottom);
      if (scrollTop === ignoreScrollToTop) return;

      if (scrollCheckTimerRef.current !== undefined) {
        clearTimeout(scrollCheckTimerRef.current);
        scrollCheckTimerRef.current = undefined;
      }
      // 提问托盘收起或工作段折叠时，浏览器会把 scrollTop 夹到新底部。这不是用户上翻，
      // 即使 scroll 和 ResizeObserver 分属不同帧，也不能解除跟随。
      if (scrollTop < lastScrollTop && remaining <= 1) return;
      if (isSelecting()) {
        stopScroll();
        return;
      }
      if (springRef.current?.ignoreEscapes) {
        state.scrollTop = lastScrollTop;
        return;
      }
      if (scrollTop < lastScrollTop) {
        // 已脱离底部锁且无活跃弹簧时，继续上滚无需再反复创建 1ms 检查定时器。
        if (state.isAtBottom || !state.escapedFromLock || springRef.current !== null) {
          // scroll 可能先于 ResizeObserver 到达，只延后判断是否真的离开了底部。
          scrollCheckTimerRef.current = setTimeout(() => {
            scrollCheckTimerRef.current = undefined;
            if (state.resizeDifference === 0) stopScroll();
          }, 1);
        }
        return;
      }
      // 滚回底部时同步恢复，否则同帧追加的内容会让视口再次落后。
      if (scrollTop > lastScrollTop) setEscapedFromLock(false);
      if (!state.escapedFromLock && nearBottom) setIsAtBottom(true);
    },
    [isSelecting, setEscapedFromLock, setIsAtBottom, state, stopScroll],
  );

  const handleWheel = useCallback(
    (event: WheelEvent) => {
      if (event.deltaY >= 0) return;
      const scrollEl = scrollElRef.current;
      if (!scrollEl || scrollEl.scrollHeight <= scrollEl.clientHeight) return;
      if (springRef.current?.ignoreEscapes) return;

      // 仅当事件命中更内层且确实存在纵向溢出的滚动子容器时才放行，常规内联元素零 getComputedStyle。
      let node = event.target instanceof HTMLElement ? event.target : null;
      while (node && node !== scrollEl) {
        if (node.scrollHeight > node.clientHeight) {
          const overflowY = getComputedStyle(node).overflowY;
          if (overflowY === "auto" || overflowY === "scroll") return;
        }
        node = node.parentElement;
      }

      stopScroll();
    },
    [stopScroll],
  );

  const scrollRef = useCallbackRef<HTMLDivElement>((node) => {
    const prev = scrollElRef.current;
    if (prev) {
      prev.removeEventListener("scroll", handleScroll);
      prev.removeEventListener("wheel", handleWheel);
    }
    scrollElRef.current = node;
    cachedTargetScrollTopRef.current = null;
    if (node) {
      node.addEventListener("scroll", handleScroll, { passive: true });
      node.addEventListener("wheel", handleWheel, { passive: true });
    }
    observeResize();
  });

  const contentRef = useCallbackRef<HTMLDivElement>((node) => {
    contentElRef.current = node;
    observeResize();
  });

  function observeResize() {
    resizeObserverRef.current?.disconnect();
    resizeObserverRef.current = null;
    const el = scrollElRef.current;
    const content = contentElRef.current;
    if (!el || !content || typeof ResizeObserver === "undefined") return;

    // 正文与视口可在同一帧一起变化，按实际可滚动距离判断底部移动方向。
    let previousBottom: number | undefined;
    const observer = new ResizeObserver(() => {
      if (el.clientHeight <= 0) return;
      const bottom = state.targetScrollTop;
      cachedTargetScrollTopRef.current = bottom;
      const difference = bottom - (previousBottom ?? bottom);
      state.resizeDifference = difference;
      const remaining = bottom - el.scrollTop;
      if (remaining < 0) state.scrollTop = bottom;
      updateIsNearBottom(remaining <= STICK_TO_BOTTOM_OFFSET_PX);

      if (difference >= 0 && state.isAtBottom && !state.escapedFromLock) {
        const animation =
          previousBottom !== undefined ? optionsRef.current.resize : optionsRef.current.initial;
        if (animation !== false) {
          void scrollToBottom({ animation, preserveScrollPosition: true });
        }
      } else if (difference < 0 && remaining <= 1) {
        setEscapedFromLock(false);
        setIsAtBottom(true);
      }

      previousBottom = bottom;

      if (resizeResetRafRef.current !== null) cancelAnimationFrame(resizeResetRafRef.current);
      if (resizeResetTimerRef.current !== undefined) clearTimeout(resizeResetTimerRef.current);
      resizeResetRafRef.current = requestAnimationFrame(() => {
        resizeResetRafRef.current = null;
        resizeResetTimerRef.current = setTimeout(() => {
          resizeResetTimerRef.current = undefined;
          if (state.resizeDifference === difference) {
            state.resizeDifference = 0;
          }
        }, 1);
      });
    });

    observer.observe(content);
    observer.observe(el);
    resizeObserverRef.current = observer;
  }

  useEffect(() => {
    const releasePointer = acquirePointerTracking();
    const unsubActivity = subscribeWindowActivity((active) => {
      if (!active) {
        cancelSpring(false);
        return;
      }
      const el = scrollElRef.current;
      if (!el || !state.isAtBottom || state.escapedFromLock || el.clientHeight <= 0) return;
      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
      cachedTargetScrollTopRef.current = maxScroll;
      if (Math.abs(el.scrollTop - maxScroll) > 1) {
        state.scrollTop = maxScroll;
      }
    });

    return () => {
      releasePointer();
      unsubActivity();
      cancelSpring(false);
      resizeObserverRef.current?.disconnect();
      resizeObserverRef.current = null;
      if (scrollCheckTimerRef.current !== undefined) clearTimeout(scrollCheckTimerRef.current);
      if (resizeResetRafRef.current !== null) cancelAnimationFrame(resizeResetRafRef.current);
      if (resizeResetTimerRef.current !== undefined) clearTimeout(resizeResetTimerRef.current);
    };
  }, [cancelSpring, state]);

  return useMemo(
    () => ({
      scrollRef,
      contentRef,
      scrollToBottom,
      stopScroll,
      isAtBottom: isAtBottom || isNearBottom,
      escapedFromLock,
      state,
    }),
    [scrollRef, contentRef, scrollToBottom, stopScroll, isAtBottom, isNearBottom, escapedFromLock, state],
  );
}

const Context = createContext<StickToBottomContext | null>(null);

export type StickToBottomProps = Omit<ComponentPropsWithoutRef<"div">, "children"> &
  StickToBottomOptions & {
    contextRef?: Ref<StickToBottomContext | null>;
    children?: ReactNode | ((context: StickToBottomContext) => ReactNode);
  };

export type StickToBottomContentProps = Omit<ComponentPropsWithoutRef<"div">, "children"> & {
  scrollClassName?: string;
  children?: ReactNode | ((context: StickToBottomContext) => ReactNode);
};

function StickToBottomRoot({
  children,
  initial,
  resize,
  damping,
  stiffness,
  mass,
  contextRef,
  ...props
}: StickToBottomProps) {
  const context = useStickToBottom({ initial, resize, damping, stiffness, mass });
  useImperativeHandle(contextRef as RefObject<StickToBottomContext | null>, () => context, [
    context,
  ]);
  return (
    <Context.Provider value={context}>
      <div {...props}>{typeof children === "function" ? children(context) : children}</div>
    </Context.Provider>
  );
}

function StickToBottomContent({
  children,
  scrollClassName,
  ...props
}: StickToBottomContentProps) {
  const context = useStickToBottomContext();
  return (
    <div
      ref={context.scrollRef}
      style={{
        height: "100%",
        width: "100%",
        scrollbarGutter: "stable both-edges",
      }}
      className={scrollClassName}
    >
      <div {...props} ref={context.contentRef}>
        {typeof children === "function" ? children(context) : children}
      </div>
    </div>
  );
}

export const StickToBottom = Object.assign(StickToBottomRoot, {
  Content: StickToBottomContent,
});

export function useStickToBottomContext(): StickToBottomContext {
  const context = useContext(Context);
  if (!context) {
    throw new Error("useStickToBottomContext must be used within a StickToBottom component");
  }
  return context;
}
