import { fireEvent, render } from "@testing-library/react";
import { useEffect, useMemo, useState } from "react";
import { expect, it, vi } from "vitest";
import { ThreadViewport, ThreadWindow, useThreadRowState } from "./thread-window";

const items = Array.from({ length: 1735 }, (_, index) => `工具 ${index}`);
const keyOf = (id: string) => id;

function Tool({ id }: { id: string }) {
  const [open, setOpen] = useThreadRowState<boolean>(id, false);
  return (
    <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>
      {id}
    </button>
  );
}

function Fixture() {
  const [root, setRoot] = useState<HTMLDivElement | null>(null);
  const viewport = useMemo(
    () => ({
      scroller: () => root,
      content: () => null,
      atBottom: () => false,
      adjust: (top: number) => {
        if (root) root.scrollTop = top;
      },
      memory: { sizes: new Map(), values: new Map() },
    }),
    [root],
  );
  return (
    <div data-testid="viewport" ref={setRoot} style={{ height: 280, overflow: "auto" }}>
      {root && (
        <ThreadViewport.Provider value={viewport}>
          <ThreadWindow
            scope="tools"
            items={items}
            rowKey={keyOf}
            render={(id) => <Tool id={id} />}
          />
        </ThreadViewport.Provider>
      )}
    </div>
  );
}
it("同一滚动容器内只挂载活动窗口，滚回时保留工具展开状态", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const height = vi
    .spyOn(HTMLElement.prototype, "offsetHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      return this.hasAttribute("data-activity-index")
        ? 28
        : Number.parseInt(this.style.height, 10) || 0;
    });
  const clientHeight = vi
    .spyOn(HTMLElement.prototype, "clientHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      return this.offsetHeight;
    });
  const scrollHeight = vi
    .spyOn(HTMLElement.prototype, "scrollHeight", "get")
    .mockReturnValue(items.length * 28);
  const rect = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      const scroller = this.closest<HTMLElement>('[data-testid="viewport"]');
      return new DOMRect(
        0,
        scroller && scroller !== this ? -scroller.scrollTop : 0,
        650,
        this.offsetHeight,
      );
    });
  const view = render(<Fixture />);
  try {
    const root = view.getByTestId("viewport");
    const first = view.getByRole("button", { name: "工具 0" });
    fireEvent.click(first);
    expect(first.getAttribute("aria-expanded")).toBe("true");
    expect(view.getAllByRole("button").length).toBeLessThan(25);
    fireEvent.scroll(root, { target: { scrollTop: 1500 * 28 } });
    expect(view.queryByRole("button", { name: "工具 0" })).toBeNull();
    expect(view.getByRole("button", { name: "工具 1500" })).toBeTruthy();
    expect(view.getAllByRole("button").length).toBeLessThan(25);
    fireEvent.scroll(root, { target: { scrollTop: 0 } });
    expect(view.getByRole("button", { name: "工具 0" }).getAttribute("aria-expanded")).toBe("true");
  } finally {
    view.unmount();
    rect.mockRestore();
    scrollHeight.mockRestore();
    clientHeight.mockRestore();
    height.mockRestore();
    vi.unstubAllGlobals();
  }
});

const mounts = new Map<string, number>();

function Counted({ id }: { id: string }) {
  useEffect(() => {
    mounts.set(id, (mounts.get(id) ?? 0) + 1);
  }, [id]);
  return <Tool id={id} />;
}

function Growing({ count }: { count: number }) {
  const [root, setRoot] = useState<HTMLDivElement | null>(null);
  const rows = useMemo(() => items.slice(0, count), [count]);
  const viewport = useMemo(
    () => ({
      scroller: () => root,
      content: () => null,
      atBottom: () => false,
      adjust: () => {},
      memory: { sizes: new Map(), values: new Map() },
    }),
    [root],
  );
  return (
    <div ref={setRoot} style={{ height: 2000, overflow: "auto" }}>
      {root && (
        <ThreadViewport.Provider value={viewport}>
          <ThreadWindow
            scope="tools"
            items={rows}
            rowKey={keyOf}
            render={(id) => <Counted id={id} />}
          />
        </ThreadViewport.Provider>
      )}
    </div>
  );
}

it("实时追加跨过窗口阈值时已有行不重挂载", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const height = vi
    .spyOn(HTMLElement.prototype, "offsetHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      return this.hasAttribute("data-activity-index")
        ? 28
        : Number.parseInt(this.style.height, 10) || 0;
    });
  const clientHeight = vi
    .spyOn(HTMLElement.prototype, "clientHeight", "get")
    .mockImplementation(function (this: HTMLElement) {
      return this.offsetHeight;
    });
  const view = render(<Growing count={16} />);
  try {
    view.rerender(<Growing count={17} />);
    expect(view.getByRole("button", { name: items[16] })).toBeTruthy();
    expect(mounts.get(items[0])).toBe(1);
  } finally {
    view.unmount();
    clientHeight.mockRestore();
    height.mockRestore();
    vi.unstubAllGlobals();
  }
});
