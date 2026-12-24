// 窗口活跃状态同步：当标签页不可见或窗口失焦（例如切往全屏游戏/其他桌面应用）时，
// 在根节点标记 `data-window-inactive="true"` 以暂停全站无限装饰动画，
// 同时通知高频流式合批与贴底逻辑自动降频或停帧，避免后台空耗 Chrome GPU 与 DWM。

import { useEffect, useState } from "react";

type Listener = (active: boolean) => void;

const listeners = new Set<Listener>();
let initialized = false;
let focused = true;
let activeState = true;
let refCount = 0;

function isDocumentHidden(): boolean {
  if (typeof document === "undefined") return false;
  return Boolean(document.hidden || document.visibilityState === "hidden");
}

function applyRootDataset(active: boolean): void {
  if (typeof document === "undefined") return;
  const root = document.documentElement;
  if (active) {
    delete root.dataset.windowInactive;
  } else {
    root.dataset.windowInactive = "true";
  }
}

function updateActivity(next: boolean): void {
  applyRootDataset(next);
  if (initialized && activeState === next) return;
  initialized = true;
  activeState = next;
  for (const listener of listeners) {
    listener(next);
  }
}

function onFocusOrPageShow(): void {
  focused = true;
  updateActivity(!isDocumentHidden());
}

function onVisibilityChange(): void {
  if (isDocumentHidden()) {
    updateActivity(false);
  } else {
    updateActivity(focused);
  }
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
  focused = false;
  updateActivity(false);
}

function onPageHide(): void {
  focused = false;
  updateActivity(false);
}

function attachGlobalListeners(): void {
  if (typeof window === "undefined" || typeof document === "undefined") return;
  if (refCount === 0) {
    updateActivity(!isDocumentHidden() && focused);
    document.addEventListener("visibilitychange", onVisibilityChange);
    window.addEventListener("focus", onFocusOrPageShow);
    window.addEventListener("pageshow", onFocusOrPageShow);
    window.addEventListener("blur", onBlur);
    window.addEventListener("pagehide", onPageHide);
  }
  refCount += 1;
}

function detachGlobalListeners(): void {
  if (refCount <= 0) return;
  refCount -= 1;
  if (refCount === 0 && typeof window !== "undefined" && typeof document !== "undefined") {
    document.removeEventListener("visibilitychange", onVisibilityChange);
    window.removeEventListener("focus", onFocusOrPageShow);
    window.removeEventListener("pageshow", onFocusOrPageShow);
    window.removeEventListener("blur", onBlur);
    window.removeEventListener("pagehide", onPageHide);
    delete document.documentElement.dataset.windowInactive;
    initialized = false;
    focused = true;
    activeState = true;
  }
}

/** 当前窗口是否可见且聚焦。 */
export function isWindowActive(): boolean {
  if (typeof document === "undefined") return true;
  if (isDocumentHidden()) return false;
  return refCount > 0 ? activeState : focused;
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
    if (typeof document !== "undefined" && typeof document.hasFocus === "function") {
      focused = document.hasFocus();
      updateActivity(!isDocumentHidden() && focused);
    }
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
