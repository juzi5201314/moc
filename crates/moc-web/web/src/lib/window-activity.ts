// 失焦时降低流式合批、贴底与轮询开销；只有页面不可见时才暂停 CSS 动画。
// 分屏、聚焦地址栏或开发者工具时页面仍可见，转圈和工作标题应继续动。

import { useEffect, useState } from "react";

type Listener = (active: boolean) => void;

const listeners = new Set<Listener>();
let activeState = true;
let refCount = 0;

function isDocumentHidden(): boolean {
  if (typeof document === "undefined") return false;
  return Boolean(document.hidden || document.visibilityState === "hidden");
}

function updateActivity(focused: boolean, hidden = isDocumentHidden()): void {
  // 从失焦到隐藏时 active 不变，仍需独立同步动画开关。
  const root = document.documentElement;
  if (hidden) root.dataset.windowInactive = "true";
  else delete root.dataset.windowInactive;

  const next = focused && !hidden;
  if (activeState === next) return;
  activeState = next;
  for (const listener of listeners) {
    listener(next);
  }
}

function onFocus(): void {
  updateActivity(true);
}

function syncActivity(): void {
  // 从后台或页面缓存恢复时，浏览器不一定补发 focus 事件。
  updateActivity(document.hasFocus());
}

function onBlur(): void {
  // 焦点进入页面内嵌子 iframe（如交互式 Widget）时窗口仍处于前台，document.hasFocus() 保持为 true。
  if (
    typeof document !== "undefined" &&
    !isDocumentHidden() &&
    document.activeElement?.tagName === "IFRAME" &&
    typeof document.hasFocus === "function" &&
    document.hasFocus()
  ) {
    return;
  }
  updateActivity(false);
}

function onPageHide(): void {
  updateActivity(false, true);
}

function attachGlobalListeners(): void {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  if (refCount === 0) {
    updateActivity(true);
    document.addEventListener("visibilitychange", syncActivity);
    window.addEventListener("focus", onFocus);
    window.addEventListener("pageshow", syncActivity);
    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", onPageHide);
  }
  refCount += 1;
}

function detachGlobalListeners(): void {
  if (refCount <= 0) return;
  refCount -= 1;
  if (refCount === 0 && typeof window !== "undefined" && typeof document !== "undefined") {
    document.removeEventListener("visibilitychange", syncActivity);
    window.removeEventListener("focus", onFocus);
    window.removeEventListener("pageshow", syncActivity);
    window.removeEventListener("blur", onBlur);
    window.removeEventListener("pagehide", onPageHide);
    delete document.documentElement.dataset.windowInactive;
    activeState = true;
  }
}

/** 当前窗口是否可见且聚焦。 */
export function isWindowActive(): boolean {
  return activeState && !isDocumentHidden();
}

/** 订阅窗口活跃态变化（进入后台/失焦为 false，恢复聚焦且可见为 true）。 */
export function subscribeWindowActivity(listener: Listener): () => void {
  attachGlobalListeners();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    detachGlobalListeners();
  };
}

/** 在根组件挂载窗口活跃态同步，并在挂载时读取初始焦点态（覆盖后台打开/热重载场景），零 React 重渲染开销。 */
export function useWindowActivitySync(): void {
  useEffect(() => {
    attachGlobalListeners();
    syncActivity();
    return () => {
      detachGlobalListeners();
    };
  }, []);
}

/**
 * 窗口活跃态感知的时钟 Hook：仅在 `active` 且窗口可见聚焦时按 `intervalMs` 推进；
 * 失焦或标签页隐藏时自动停表避免后台空跑 React 重渲染，恢复活跃时立即对齐当前时间并重启。
 */
export function useWindowAwareNow(active: boolean, intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    let timer: ReturnType<typeof setInterval> | null = null;
    const stop = () => {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
    };
    const start = () => {
      stop();
      setNow(Date.now());
      timer = setInterval(() => setNow(Date.now()), intervalMs);
    };
    const unsubscribe = subscribeWindowActivity((windowActive) => {
      if (windowActive) start();
      else stop();
    });
    if (isWindowActive()) start();
    return () => {
      unsubscribe();
      stop();
    };
  }, [active, intervalMs]);
  return now;
}
