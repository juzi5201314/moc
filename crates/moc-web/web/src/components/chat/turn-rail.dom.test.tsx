import { act, fireEvent, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { clockTime } from "@/lib/format";
import {
  compactPreview,
  findNearestHistoryRailIndex,
  mergeTurnRailItems,
  type TurnRailItem,
} from "@/lib/turn-rail";
import { TurnRail } from "./turn-rail";

afterEach(() => {
  vi.restoreAllMocks();
});

describe("turn-rail projection helpers", () => {
  it("剥离 Markdown 标记同时保留标识符下划线并正确截断", () => {
    expect(
      compactPreview(
        "## 排查结论\n\n排查了 `ses_848d7a67.jsonl.zst` 的 [原始记录](file:///tmp/a)，对照 **HEAD**。",
        180,
        true,
      ),
    ).toBe("排查结论 排查了 ses_848d7a67.jsonl.zst 的 原始记录，对照 HEAD。");
    expect(compactPreview("abcdef", 4, false)).toBe("abcd…");
  });

  it("合并历史索引与实时轮次时去重并支持按 turnOffset 二分反查", () => {
    const merged = mergeTurnRailItems(
      [
        {
          turn_offset: 0,
          entry_id: "e0",
          at_ms: 1000,
          prompt: "第一轮",
          reply: "回答一",
        },
        {
          turn_offset: 2,
          entry_id: "e2",
          at_ms: 2000,
          prompt: "第三轮",
          reply: "回答三",
        },
      ],
      [
        {
          kind: "live",
          key: "entry:e2",
          turnId: "t2",
          entryId: "e2",
          atMs: 2000,
          prompt: "第三轮（实时）",
          reply: "回答三",
        },
        {
          kind: "live",
          key: "entry:e3",
          turnId: "t3",
          entryId: "e3",
          atMs: 3000,
          prompt: "第四轮",
          reply: "回答四",
        },
      ],
    );
    expect(merged.map((item) => item.key)).toEqual(["entry:e0", "entry:e2", "entry:e3"]);
    expect(merged[1].kind).toBe("live");
    expect(findNearestHistoryRailIndex(merged, 0)).toBe(0);
    expect(findNearestHistoryRailIndex(merged, 1)).toBe(0);
  });
});

describe("TurnRail component", () => {
  const sampleItems: TurnRailItem[] = [
    {
      kind: "history",
      key: "entry:u1",
      turnOffset: 0,
      entryId: "u1",
      atMs: new Date(2026, 11, 20, 13, 24).getTime(),
      prompt: "排查压缩摘要采纳逻辑",
      reply: "已定位到 history.rs 的跨页对齐问题。",
    },
    {
      kind: "live",
      key: "entry:u2",
      turnId: "t2",
      entryId: "u2",
      atMs: new Date(2026, 11, 20, 13, 35).getTime(),
      prompt: "继续",
      reply: "补充了离线回归测试并通过验证。",
    },
  ];

  function setupDom(gutterPx: number, overflowPx = 0) {
    const scroller = document.createElement("div");
    const content = document.createElement("div");
    scroller.appendChild(content);
    let currentOverflow = overflowPx;
    vi.spyOn(scroller, "clientWidth", "get").mockReturnValue(800);
    vi.spyOn(scroller, "clientHeight", "get").mockReturnValue(600);
    vi.spyOn(scroller, "scrollHeight", "get").mockImplementation(() => 600 + currentOverflow);
    vi.spyOn(content, "clientWidth", "get").mockReturnValue(800 - gutterPx * 2);
    vi.spyOn(scroller, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 800, 600));
    vi.spyOn(content, "getBoundingClientRect").mockReturnValue(
      new DOMRect(gutterPx, 0, 800 - gutterPx * 2, 600),
    );
    return {
      scroller,
      content,
      setOverflow(next: number) {
        currentOverflow = next;
      },
    };
  }

  it("空列表或仅一条用户消息且未超出一屏时不渲染刻度轨", () => {
    const { scroller, content } = setupDom(80, 0);
    const { container, rerender } = render(
      <TurnRail
        items={[]}
        scrollElement={() => scroller}
        contentElement={() => content}
        historyPaddingStart={32}
        historyMemory={() => undefined}
        onJump={vi.fn()}
      />,
    );
    expect(container.querySelector("[data-turn-rail]")).toBeNull();

    rerender(
      <TurnRail
        items={[sampleItems[0]]}
        scrollElement={() => scroller}
        contentElement={() => content}
        historyPaddingStart={32}
        historyMemory={() => undefined}
        onJump={vi.fn()}
      />,
    );
    expect(container.querySelector("[data-turn-rail]")).toBeNull();
  });

  it("仅一条用户消息且内容超出一屏时显示刻度轨并支持回到开头，缩回一屏后自动隐藏", () => {
    const callbacks = new Set<ResizeObserverCallback>();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        private cb: ResizeObserverCallback;
        constructor(cb: ResizeObserverCallback) {
          this.cb = cb;
          callbacks.add(cb);
        }
        observe() {}
        unobserve() {}
        disconnect() {
          callbacks.delete(this.cb);
        }
      },
    );
    try {
      const { scroller, content, setOverflow } = setupDom(80, 0);
      const onJump = vi.fn();
      const { container } = render(
        <TurnRail
          items={[sampleItems[0]]}
          scrollElement={() => scroller}
          contentElement={() => content}
          historyPaddingStart={32}
          historyMemory={() => undefined}
          onJump={onJump}
        />,
      );
      expect(container.querySelector("[data-turn-rail]")).toBeNull();

      // 内容流式增高超出一屏后，经 ResizeObserver 自动显现单条刻度。
      setOverflow(320);
      act(() => {
        for (const cb of callbacks) cb([], {} as ResizeObserver);
      });

      const tick = container.querySelector<HTMLButtonElement>('[data-rail-index="0"]');
      expect(tick).not.toBeNull();
      if (!tick) return;

      fireEvent.mouseEnter(tick);
      const card = container.querySelector<HTMLButtonElement>("[data-turn-rail-card]");
      expect(card).not.toBeNull();
      expect(card?.textContent).toContain("1 / 1");

      fireEvent.click(tick);
      expect(onJump).toHaveBeenCalledWith(sampleItems[0]);

      // 折叠回一屏内后收起刻度轨并清除悬停态，再次超出时不残留旧预览卡。
      setOverflow(0);
      act(() => {
        for (const cb of callbacks) cb([], {} as ResizeObserver);
      });
      expect(container.querySelector("[data-turn-rail]")).toBeNull();

      setOverflow(320);
      act(() => {
        for (const cb of callbacks) cb([], {} as ResizeObserver);
      });
      expect(container.querySelector("[data-turn-rail]")).not.toBeNull();
      expect(container.querySelector("[data-turn-rail-card]")).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("左留白充足时常驻扁横线，悬停展示单条跟手预览卡并点击触发跳转", () => {
    const { scroller, content } = setupDom(80);
    const onJump = vi.fn();
    const { container } = render(
      <TurnRail
        items={sampleItems}
        scrollElement={() => scroller}
        contentElement={() => content}
        historyPaddingStart={32}
        historyMemory={() => undefined}
        onJump={onJump}
      />,
    );
    const host = container.querySelector<HTMLElement>("[data-turn-rail]");
    expect(host?.dataset.tight).toBe("false");
    expect(container.querySelector("[data-turn-rail-hotzone]")).toBeNull();

    const firstTick = container.querySelector<HTMLButtonElement>('[data-rail-index="0"]');
    expect(firstTick).not.toBeNull();
    if (!firstTick) return;

    fireEvent.mouseEnter(firstTick);
    const card = container.querySelector<HTMLButtonElement>("[data-turn-rail-card]");
    expect(card).not.toBeNull();
    expect(card?.textContent).toContain("排查压缩摘要采纳逻辑");
    expect(card?.textContent).toContain("已定位到 history.rs 的跨页对齐问题。");
    expect(card?.textContent).toContain("1 / 2");
    expect(card?.textContent).toContain(clockTime(sampleItems[0].atMs));

    fireEvent.click(firstTick);
    expect(onJump).toHaveBeenCalledWith(sampleItems[0]);
  });

  it("左留白紧凑时默认隐藏并通过左侧热区悬停显现覆盖正文", () => {
    const { scroller, content } = setupDom(24);
    const { container } = render(
      <TurnRail
        items={sampleItems}
        scrollElement={() => scroller}
        contentElement={() => content}
        historyPaddingStart={32}
        historyMemory={() => undefined}
        onJump={vi.fn()}
      />,
    );
    const host = container.querySelector<HTMLElement>("[data-turn-rail]");
    expect(host?.dataset.tight).toBe("true");
    const hotzone = container.querySelector<HTMLElement>("[data-turn-rail-hotzone]");
    expect(hotzone).not.toBeNull();
    if (!hotzone) return;

    fireEvent.mouseEnter(hotzone);
    // 唤醒后热区交由刻度容器接管，刻度轨变为可见。
    expect(container.querySelector("[data-turn-rail-hotzone]")).toBeNull();
    const tick = container.querySelector<HTMLButtonElement>('[data-rail-index="1"]');
    expect(tick).not.toBeNull();
    if (tick) {
      fireEvent.mouseEnter(tick);
      expect(container.querySelector("[data-turn-rail-card]")?.textContent).toContain("2 / 2");
    }
  });

  it("提供虚拟器位置解析器后，滚动采样直接定位当前轮次而不触发 DOM 查询与几何回读", () => {
    const { scroller, content } = setupDom(80);
    const querySpy = vi.spyOn(scroller, "querySelectorAll");
    const rectSpy = vi.spyOn(scroller, "getBoundingClientRect");
    let currentIndex = 1;
    const resolveActiveIndex = vi.fn(() => currentIndex);
    const rafCallbacks: FrameRequestCallback[] = [];
    vi.spyOn(window, "requestAnimationFrame").mockImplementation((cb) => {
      rafCallbacks.push(cb);
      return rafCallbacks.length;
    });

    const { container } = render(
      <TurnRail
        items={sampleItems}
        scrollElement={() => scroller}
        contentElement={() => content}
        historyPaddingStart={32}
        historyMemory={() => undefined}
        resolveActiveIndex={resolveActiveIndex}
        onJump={vi.fn()}
      />,
    );

    // 清除首次布局测量产生的调用，仅观测滚屏帧采样。
    querySpy.mockClear();
    rectSpy.mockClear();
    currentIndex = 0;

    fireEvent.scroll(scroller);
    act(() => {
      for (const cb of rafCallbacks.splice(0)) cb(16);
    });

    expect(resolveActiveIndex).toHaveBeenCalled();
    expect(querySpy).not.toHaveBeenCalled();
    expect(rectSpy).not.toHaveBeenCalled();
    expect(container.querySelector('[data-rail-index="0"]')?.getAttribute("aria-current")).toBe(
      "location",
    );
  });
});
