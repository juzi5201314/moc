import { DndContext } from "@dnd-kit/core";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { TabStrip } from "./tab-strip";

let resizeCallback: ResizeObserverCallback | null = null;

class MockResizeObserver {
  constructor(cb: ResizeObserverCallback) {
    resizeCallback = cb;
  }
  observe() {}
  unobserve() {}
  disconnect() {}
}

beforeEach(() => {
  resizeCallback = null;
  vi.stubGlobal("ResizeObserver", MockResizeObserver);
  localStorage.clear();
  usePanel.setState({ bySession: {}, legacyConsumed: true });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
  usePanel.setState({ bySession: {}, legacyConsumed: true });
});

function renderStrip(sessionId: string) {
  return render(
    <TooltipProvider>
      <DndContext>
        <TabStrip sessionId={sessionId} groupId="primary" isDropTarget={false} />
      </DndContext>
    </TooltipProvider>,
  );
}

describe("TabStrip 交互", () => {
  it("点击 + 不插入占位标签而是高亮 + 按钮，打开实际标签后出现并退出 Launcher", () => {
    const sid = "s-strip-1";
    usePanel.getState().openTab(sid, { kind: "changes" }, { preview: false });
    usePanel.getState().openTab(sid, { kind: "btw" }, { preview: false });

    const view = renderStrip(sid);
    const scrollEl = view.container.querySelector(
      '[data-slot="tab-strip-scroll"]',
    ) as HTMLDivElement;
    const plusBtn = view.getByRole("button", { name: t("nt.open") });

    expect(scrollEl.querySelectorAll('[role="button"]').length).toBe(2);
    expect(plusBtn.getAttribute("aria-pressed")).toBeNull();

    // 点击 `+`：标签条内不出现新标签占位，仅 `+` 激活。
    fireEvent.click(plusBtn);
    expect(selectSessionPanel(usePanel.getState(), sid).groups.primary.launcher).toBe(true);
    expect(scrollEl.querySelectorAll('[role="button"]').length).toBe(2);
    expect(plusBtn.getAttribute("aria-pressed")).toBe("true");

    // 打开实际标签：标签条出现第 3 个真实标签，`+` 退出激活态。
    act(() => {
      usePanel.getState().openTab(sid, { kind: "jobs" }, { group: "primary", preview: false });
    });
    expect(selectSessionPanel(usePanel.getState(), sid).groups.primary.launcher).toBe(false);
    expect(scrollEl.querySelectorAll('[role="button"]').length).toBe(3);
    expect(plusBtn.getAttribute("aria-pressed")).toBeNull();
  });

  it("标签溢出时动态居中当前选中标签，并支持悬停滚轮左右平移", () => {
    const sid = "s-strip-2";
    const files = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"];
    for (const name of files) {
      usePanel
        .getState()
        .openTab(
          sid,
          { kind: "file", target: { kind: "fs", path: `/w/${name}` } },
          { preview: false },
        );
    }
    // 先选中中间的 c.ts
    usePanel.getState().activateTab(sid, "file:fs:/w/c.ts");

    const view = renderStrip(sid);
    const scrollEl = view.container.querySelector(
      '[data-slot="tab-strip-scroll"]',
    ) as HTMLDivElement;

    // 模拟 5 个各 100px 宽的标签（总宽 500px）与 200px 视口。
    let clientWidth = 200;
    const scrollWidth = 500;
    let scrollLeft = 0;
    Object.defineProperty(scrollEl, "clientWidth", { get: () => clientWidth, configurable: true });
    Object.defineProperty(scrollEl, "scrollWidth", { get: () => scrollWidth, configurable: true });
    Object.defineProperty(scrollEl, "scrollLeft", {
      get: () => scrollLeft,
      set: (value: number) => {
        scrollLeft = Math.max(0, Math.min(scrollWidth - clientWidth, value));
      },
      configurable: true,
    });
    scrollEl.scrollTo = ((arg: ScrollToOptions | number) => {
      const left = typeof arg === "number" ? arg : (arg.left ?? 0);
      scrollEl.scrollLeft = left;
    }) as typeof scrollEl.scrollTo;
    scrollEl.getBoundingClientRect = () =>
      ({
        left: 0,
        right: clientWidth,
        width: clientWidth,
        top: 0,
        bottom: 28,
        height: 28,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;

    const tabEls = Array.from(scrollEl.querySelectorAll<HTMLDivElement>('[role="button"]'));
    tabEls.forEach((el, idx) => {
      el.getBoundingClientRect = () =>
        ({
          left: idx * 100 - scrollLeft,
          right: (idx + 1) * 100 - scrollLeft,
          width: 100,
          top: 0,
          bottom: 28,
          height: 28,
          x: idx * 100 - scrollLeft,
          y: 0,
          toJSON: () => {},
        }) as DOMRect;
    });

    // 切换到 d.ts（中心在 350px，视口 200px → 居中 scrollLeft 应为 250px）。
    act(() => {
      usePanel.getState().activateTab(sid, "file:fs:/w/d.ts");
    });
    expect(scrollLeft).toBe(250);

    // 拖动改宽到 160px（d.ts 中心 350px，半视口 80px → 居中 scrollLeft 应即时跟到 270px）。
    clientWidth = 160;
    act(() => {
      resizeCallback?.([], {} as ResizeObserver);
    });
    expect(scrollLeft).toBe(270);

    // 鼠标在标签条上使用垂直滚轮（deltaY = -120）应向左平移 tabs。
    const wheelEvent = new WheelEvent("wheel", { deltaY: -120, cancelable: true });
    scrollEl.dispatchEvent(wheelEvent);
    expect(wheelEvent.defaultPrevented).toBe(true);
    expect(scrollLeft).toBe(150);

    // 向下滚轮（deltaY = 80）应向右平移 tabs。
    const wheelRight = new WheelEvent("wheel", { deltaY: 80, cancelable: true });
    scrollEl.dispatchEvent(wheelRight);
    expect(scrollLeft).toBe(230);
  });
});
