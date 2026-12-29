import { useCallback, useRef, useSyncExternalStore } from "react";
import { relativeTime } from "@/lib/format";
import { isWindowActive, subscribeWindowClock } from "@/lib/window-activity";

// 观察已挂载的时间标签，但每分钟只通知仍在视口内的标签。
const observed = new Map<Element, () => void>();
const visible = new Set<() => void>();
let observer: IntersectionObserver | undefined;
let stopClock: (() => void) | undefined;

function refreshVisible() {
  for (const notify of visible) notify();
}

function setVisible(notify: () => void, shown: boolean) {
  if (shown) {
    visible.add(notify);
    if (!stopClock) stopClock = subscribeWindowClock(60_000, refreshVisible);
    else if (isWindowActive()) notify();
  } else if (visible.delete(notify) && visible.size === 0) {
    stopClock?.();
    stopClock = undefined;
  }
}

function observeTime(node: Element, notify: () => void) {
  observer ??= new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const listener = observed.get(entry.target);
      if (listener) setVisible(listener, entry.isIntersecting);
    }
  });
  observed.set(node, notify);
  observer.observe(node);
  return () => {
    setVisible(notify, false);
    observed.delete(node);
    observer?.unobserve(node);
    if (observed.size === 0) {
      observer?.disconnect();
      observer = undefined;
    }
  };
}

export function SessionTime({ atMs }: { atMs: number }) {
  const ref = useRef<HTMLSpanElement>(null);
  const subscribe = useCallback((notify: () => void) => {
    const node = ref.current;
    if (!node) return () => {};
    return observeTime(node, notify);
  }, []);
  // 以文案为快照：仍然是「1 小时前」时连标签本身也不重渲染。
  const label = useSyncExternalStore(subscribe, () => relativeTime(atMs));
  return <span ref={ref}>{label}</span>;
}
