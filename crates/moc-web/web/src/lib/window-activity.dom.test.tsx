import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { isWindowActive, subscribeWindowActivity, useWindowActivitySync } from "./window-activity";

function SyncHost() {
  useWindowActivitySync();
  return null;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("window-activity", () => {
  it("失焦、隐藏与聚焦时同步根节点 data-window-inactive 并通知订阅者", () => {
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const changes: boolean[] = [];
    const unsubscribe = subscribeWindowActivity((active) => changes.push(active));
    const view = render(<SyncHost />);

    try {
      expect(isWindowActive()).toBe(true);
      expect(document.documentElement.dataset.windowInactive).toBeUndefined();

      fireEvent(window, new Event("blur"));
      expect(isWindowActive()).toBe(false);
      expect(document.documentElement.dataset.windowInactive).toBe("true");
      expect(changes).toEqual([false]);

      fireEvent(window, new Event("focus"));
      expect(isWindowActive()).toBe(true);
      expect(document.documentElement.dataset.windowInactive).toBeUndefined();
      expect(changes).toEqual([false, true]);

      hidden.mockReturnValue(true);
      fireEvent(document, new Event("visibilitychange"));
      expect(isWindowActive()).toBe(false);
      expect(document.documentElement.dataset.windowInactive).toBe("true");
      expect(changes).toEqual([false, true, false]);

      hidden.mockReturnValue(false);
      fireEvent(document, new Event("visibilitychange"));
      expect(isWindowActive()).toBe(true);
      expect(document.documentElement.dataset.windowInactive).toBeUndefined();
      expect(changes).toEqual([false, true, false, true]);
    } finally {
      view.unmount();
      unsubscribe();
    }
  });

  it("焦点切入页面内嵌 iframe 且窗口仍聚焦时不误判为失焦", () => {
    vi.spyOn(document, "hidden", "get").mockReturnValue(false);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    const view = render(
      <>
        <SyncHost />
        <iframe title="widget" />
      </>,
    );
    const iframe = view.container.querySelector("iframe");
    if (!iframe) throw new Error("missing iframe");
    vi.spyOn(document, "activeElement", "get").mockReturnValue(iframe);

    try {
      fireEvent(window, new Event("blur"));
      expect(isWindowActive()).toBe(true);
      expect(document.documentElement.dataset.windowInactive).toBeUndefined();
    } finally {
      view.unmount();
    }
  });
});
