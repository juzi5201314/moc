import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  isWindowActive,
  subscribeWindowActivity,
  useWindowActivitySync,
  useWindowAwareNow,
} from "./window-activity";

function SyncHost() {
  useWindowActivitySync();
  return null;
}

function Clock({ active, onRender }: { active: boolean; onRender: () => void }) {
  onRender();
  const now = useWindowAwareNow(active, 1000);
  return <output data-testid="now">{now}</output>;
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("window-activity", () => {
  it("失焦时只降低后台工作频率，页面隐藏时才暂停动画", () => {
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
      expect(document.documentElement.dataset.windowInactive).toBeUndefined();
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

  it("页签恢复可见时即使没有 focus 事件也要恢复动画并重新核对焦点", () => {
    const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    render(<SyncHost />);
    expect(isWindowActive()).toBe(false);
    expect(document.documentElement.dataset.windowInactive).toBeUndefined();
    hidden.mockReturnValue(true);
    fireEvent(document, new Event("visibilitychange"));
    expect(document.documentElement.dataset.windowInactive).toBe("true");
    hidden.mockReturnValue(false);
    focused.mockReturnValue(true);
    fireEvent(document, new Event("visibilitychange"));
    expect(document.documentElement.dataset.windowInactive).toBeUndefined();
    expect(isWindowActive()).toBe(true);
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

  it("useWindowAwareNow 失焦停表、聚焦立即同步并恢复推进", () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    vi.setSystemTime(new Date("2026-01-01T00:00:00Z"));
    vi.spyOn(document, "hidden", "get").mockReturnValue(false);
    vi.spyOn(document, "hasFocus").mockReturnValue(true);

    let renderCount = 0;
    const onRender = () => {
      renderCount += 1;
    };

    const view = render(
      <>
        <SyncHost />
        <Clock active onRender={onRender} />
      </>,
    );

    try {
      const t0 = Date.now();
      expect(Number(view.getByTestId("now").textContent)).toBe(t0);

      act(() => {
        vi.advanceTimersByTime(2000);
      });
      expect(Number(view.getByTestId("now").textContent)).toBe(t0 + 2000);

      // 失焦后推进 10 秒：不应触发任何定时重渲染。
      const rendersBeforeBlur = renderCount;
      act(() => {
        fireEvent(window, new Event("blur"));
      });
      act(() => {
        vi.advanceTimersByTime(10_000);
      });
      expect(renderCount).toBe(rendersBeforeBlur);
      expect(Number(view.getByTestId("now").textContent)).toBe(t0 + 2000);

      // 重新聚焦立即对齐到最新时间，且恢复每秒推进。
      act(() => {
        fireEvent(window, new Event("focus"));
      });
      expect(Number(view.getByTestId("now").textContent)).toBe(t0 + 12_000);
      act(() => {
        vi.advanceTimersByTime(1000);
      });
      expect(Number(view.getByTestId("now").textContent)).toBe(t0 + 13_000);
    } finally {
      view.unmount();
      vi.useRealTimers();
    }
  });
});
