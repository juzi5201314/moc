import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { MessageResponse } from "@/components/ai-elements/message";
import { ThreadViewport } from "@/components/chat/thread-window";
import { PlanMarkdown } from "@/components/plan/plan-markdown";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { useBtw } from "@/store/btw";
import { useComposer } from "@/store/composer";
import { usePanel } from "@/store/panel";
import { useTabs } from "@/store/tabs";
import { clearThreadScroll, threadWindowMemory } from "@/store/thread-scroll";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { ChatOutlineProvider, ChatOutlineSlot, MarkdownOutline } from "./markdown-outline";
import { ChatReadingArea, MarkdownReader, useReadingArea } from "./markdown-reader";
import { ReadingSelection } from "./markdown-selection";

const sessionId = "reading-test";
const writeText = vi.fn().mockResolvedValue(undefined);
const originalClipboard = navigator.clipboard;
function snapshot<T>(store: { getState: () => T; setState: (state: T) => void }) {
  const initial = store.getState();
  return () => store.setState(initial);
}
const restore = [
  snapshot(useTabs),
  snapshot(useTranscript),
  snapshot(useBtw),
  snapshot(useComposer),
  snapshot(usePanel),
  snapshot(useUi),
];

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
});
afterEach(() => {
  cleanup();
  window.getSelection()?.removeAllRanges();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: originalClipboard });
  writeText.mockClear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  clearThreadScroll(sessionId);
  for (const reset of restore) reset();
});

function Reader({
  md,
  plan = false,
  streaming = false,
  chat = false,
  annotate,
}: {
  md: string;
  plan?: boolean;
  streaming?: boolean;
  chat?: boolean;
  annotate?: () => void;
}) {
  const scroll = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const area = useReadingArea(scroll);
  const message = (
    <MessageResponse
      readingId={chat ? "first" : undefined}
      isAnimating={streaming}
      mode={streaming ? "streaming" : "static"}
    >
      {md}
    </MessageResponse>
  );
  return (
    <TooltipProvider>
      <ChatOutlineProvider>
        <ChatOutlineSlot />
        <MarkdownOutline area={area} chatContent={chat ? content : undefined} />
        <div ref={scroll} data-testid="scroll">
          <div ref={content} data-testid="column">
            {chat ? (
              <ThreadViewport.Provider
                value={{
                  scroller: () => scroll.current,
                  content: () => content.current,
                  memory: threadWindowMemory(sessionId, false),
                  atBottom: () => false,
                  adjust: vi.fn(),
                }}
              >
                <ChatReadingArea.Provider value={area}>
                  {message}
                  <MessageResponse readingId="second" mode="static">
                    另一条短回复
                  </MessageResponse>
                </ChatReadingArea.Provider>
              </ThreadViewport.Provider>
            ) : (
              <MarkdownReader area={area}>
                {plan ? <PlanMarkdown markdown={md} onAnnotate={annotate} /> : message}
              </MarkdownReader>
            )}
          </div>
        </div>
        <ReadingSelection area={area} sessionId={sessionId} plan={plan} onAnnotate={annotate} />
      </ChatOutlineProvider>
    </TooltipProvider>
  );
}

const sample = "## 第一节\n\n#### 重复 `A`\n\n内文\n\n#### 重复 **A**\n\n结尾\n\n## 其他\n\n未折叠";

it("单标题流式正文继续收纳新段落，选区跨回复时不显示浮条", async () => {
  const md = "## 标题\n\n第一段";
  const view = render(<Reader chat md={md} streaming />);
  fireEvent.click(view.getByRole("button", { name: t("md.toggle_section") }));
  const appended = `${md}\n\n新段落`;
  view.rerender(<Reader chat md={appended} streaming />);
  await waitFor(() => expect(view.getByText("新段落").hasAttribute("hidden")).toBe(true));
  expect(view.queryByRole("button", { name: t("md.outline") })).toBeNull();
  view.rerender(<Reader chat md={appended} />);
  expect(view.getByText("新段落").hasAttribute("hidden")).toBe(true);
  fireEvent.click(view.getByRole("button", { name: t("md.toggle_section") }));
  const range = document.createRange();
  range.setStart(view.getByText("第一段"), 0);
  range.setEnd(view.getByText("另一条短回复"), 1);
  window.getSelection()?.addRange(range);
  fireEvent.mouseUp(window);
  expect(view.queryByRole("toolbar")).toBeNull();
});

it("目录保留跳级与重名标题，折叠父节不重置子节，跳转只展开目标路径", async () => {
  const view = render(<Reader md={sample} plan annotate={vi.fn()} />);
  const toggles = view.getAllByRole("button", { name: t("md.toggle_section") });
  const body = view.getByText("内文");
  fireEvent.click(toggles[1]);
  fireEvent.click(toggles[0]);
  expect(toggles[1].closest("[data-md-hidden]")).toBeTruthy();
  expect(view.getByText("未折叠").closest("[data-md-hidden]")).toBeNull();
  fireEvent.click(toggles[0]);
  expect(body.closest("[data-md-hidden]")).toBeTruthy();
  fireEvent.click(view.getByRole("button", { name: t("md.outline") }));
  const choices = await view.findAllByTitle("重复 A");
  expect(choices[0].style.paddingLeft).toBe("20px");
  fireEvent.click(view.getByText(t("md.fold_all")));
  fireEvent.click(choices[1]);
  expect(view.getByText("结尾").closest("[data-md-hidden]")).toBeNull();
  expect(body.closest("[data-md-hidden]")).toBeTruthy();
  expect(view.getByText("未折叠").closest("[data-md-hidden]")).toBeTruthy();
});

it("会话右轨锁定当前正文，窄屏只用顶栏，贴底短回复不借用上条目录", async () => {
  const view = render(<Reader md={sample} chat />);
  const host = view.getByTestId("scroll");
  const [first, second] = view.container.querySelectorAll<HTMLElement>("[data-md-reader]");
  vi.spyOn(host, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 800, 500));
  vi.spyOn(host, "clientWidth", "get").mockReturnValue(800);
  vi.spyOn(host, "clientHeight", "get").mockReturnValue(500);
  vi.spyOn(host, "scrollHeight", "get").mockReturnValue(800);
  const column = vi
    .spyOn(view.getByTestId("column"), "getBoundingClientRect")
    .mockReturnValue(new DOMRect(80, 0, 640, 800));
  vi.spyOn(first, "getBoundingClientRect").mockReturnValue(new DOMRect(80, -50, 640, 420));
  vi.spyOn(second, "getBoundingClientRect").mockReturnValue(new DOMRect(80, 380, 640, 60));
  fireEvent.scroll(host);
  const rail = await view.findByRole("navigation");
  expect(rail.querySelectorAll("[data-md-tick]")).toHaveLength(4);
  fireEvent.mouseEnter(rail);
  expect(view.getAllByTitle("重复 A")).toHaveLength(2);
  const ticks = rail.querySelectorAll("button[data-md-tick]");
  fireEvent.keyDown(ticks[0], { key: "ArrowDown" });
  expect(document.activeElement).toBe(ticks[1]);
  fireEvent.keyDown(ticks[1], { key: "Escape" });
  expect(view.queryByTitle("重复 A")).toBeNull();
  fireEvent.mouseLeave(rail);
  column.mockReturnValue(new DOMRect(24, 0, 752, 800));
  fireEvent.scroll(host);
  const icon = await view.findByRole("button", { name: t("md.outline") });
  expect(view.queryByRole("navigation")).toBeNull();
  host.scrollTop = 300;
  fireEvent.scroll(host);
  await waitFor(() => expect(icon.isConnected).toBe(false));
});

it("流式 SVG 只画安全的完整图元，收齐围栏后再开放导出", async () => {
  const start = '```svg\n<svg viewBox="0 0 80 60" width="100%"';
  const view = render(<Reader chat md={start} streaming />);
  const figure = () => view.container.querySelector("svg.moc-svg-figure");
  expect(view.container.querySelector("pre")).toBeNull();
  const drawing = [
    `${start}><g fill="var(--fg)">`,
    '<script>alert(1)</script><use href="https://example.org/x"/>',
    '<circle r="4" onload="alert(2)"/>',
    ...Array(25).fill("<!-- > <rect/> -->"),
    '<path d="M0 0',
  ].join("\n");
  view.rerender(<Reader chat md={drawing} streaming />);
  await waitFor(() => expect(figure()?.querySelector("circle")).toBeTruthy());
  expect(figure()?.getAttribute("viewBox")).toBe("0 0 80 60");
  expect(figure()?.querySelector("g")?.getAttribute("fill")).toBe("#171717");
  expect(figure()?.querySelector("path, script, [onload], [href], rect")).toBeNull();
  expect(view.container.querySelector("[data-md-code], [data-md-svg] button")).toBeNull();
  document.documentElement.classList.add("dark");
  try {
    await waitFor(() => expect(figure()?.querySelector("g")?.getAttribute("fill")).toBe("#ededef"));
  } finally {
    document.documentElement.classList.remove("dark");
  }

  const more = `${drawing}L4 4"/>`;
  view.rerender(<Reader chat md={more} streaming />);
  await waitFor(() => expect(figure()?.querySelector("path")).toBeTruthy());
  view.rerender(<Reader chat md={`${more}</g></svg>\n\`\`\``} streaming />);
  expect(await view.findByRole("button", { name: t("sk.copy_svg") })).toBeTruthy();
  expect(figure()?.querySelector("path")?.getAttribute("d")).toBe("M0 0L4 4");

  view.rerender(<Reader chat md={drawing} />);
  expect(figure()).toBeNull();
  expect(view.container.querySelector("[data-md-code]")).not.toBeNull();
});

it("长代码跨 24 行后可复制全文，手动展开跨流式转静态及虚拟重挂保留", async () => {
  const source = (n: number) => Array.from({ length: n }, (_, i) => `line-${i + 1}`).join("\n");
  const code = (n: number) => `\`\`\`txt\n${source(n)}\n\`\`\``;
  const view = render(<Reader chat md={code(24)} streaming />);
  expect(view.queryByText(t("md.show_lines", { n: 24 }))).toBeNull();
  view.rerender(<Reader chat md={code(25)} streaming />);
  const expand = await view.findByText(t("md.show_lines", { n: 25 }));
  expect(view.container.querySelector("pre")?.textContent).not.toContain("line-25");
  fireEvent.click(
    view.container.querySelector<HTMLElement>(
      `[data-md-actions] [aria-label="${t("msg.copy_code")}"]`,
    ) as HTMLElement,
  );
  expect(writeText).toHaveBeenCalledWith(source(25));
  fireEvent.click(expand);
  view.rerender(<Reader chat md={code(26)} streaming />);
  fireEvent.click(
    view.container.querySelector<HTMLElement>(
      `[data-md-actions] [aria-label="${t("msg.copy_code")}"]`,
    ) as HTMLElement,
  );
  expect(writeText).toHaveBeenLastCalledWith(source(26));
  await waitFor(() =>
    expect(view.container.querySelector("pre")?.textContent).toContain("line-26"),
  );
  view.unmount();
  const restored = render(<Reader chat md={code(26)} />);
  expect(restored.container.querySelector("pre")?.textContent).toContain("line-26");
  fireEvent.click(restored.getByRole("button", { name: t("fe.wrap") }));
  expect(restored.container.querySelector("[data-md-code]")?.getAttribute("data-wrap")).toBe(
    "true",
  );
  fireEvent.click(restored.getByRole("button", { name: t("md.expand_code") }));
  expect(restored.getByRole("dialog").textContent).toContain("line-26");
});

it("宽表格独立放大与复制，不修改原表的滚动位置", async () => {
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(200);
  vi.spyOn(HTMLElement.prototype, "scrollWidth", "get").mockReturnValue(360);
  const view = render(<Reader md={"| 参数 | 值 |\n| --- | --- |\n| a | 1 |"} />);
  const box = view.container.querySelector('[data-streamdown="table-scroll"]') as HTMLElement;
  box.scrollLeft = 67;
  fireEvent.click(view.getByRole("button", { name: t("md.expand_table") }));
  const dialog = within(view.getByRole("dialog"));
  expect(dialog.getByRole("table")).toBeTruthy();
  fireEvent.click(dialog.getByText(t("md.copy_tsv")));
  expect(writeText).toHaveBeenCalledWith("参数\t值\na\t1");
  fireEvent.click(dialog.getByText(t("pr.copy_md")));
  expect(writeText).toHaveBeenCalledWith("| 参数 | 值 |\n| --- | --- |\n| a | 1 |");
  fireEvent.keyDown(document, { key: "Escape" });
  await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
  expect(box.scrollLeft).toBe(67);
});

it("Plan 复用选区浮条，引用和 BTW 追加到不同草稿，绝不自动发送", () => {
  useTranscript.setState({ bySession: { [sessionId]: { info: {} } as never } });
  useTabs.setState({ active: sessionId });
  useComposer.getState().setText(sessionId, "草稿");
  useBtw.getState().setDraft(sessionId, "旁路");
  const ask = vi.spyOn(useBtw.getState(), "ask");
  const annotate = vi.fn();
  const view = render(<Reader md={"## 标题\n\n一段话"} plan annotate={annotate} />);
  const select = () => {
    const range = document.createRange();
    range.selectNodeContents(view.getByText("一段话"));
    range.getBoundingClientRect = () => new DOMRect(40, 80, 100, 20);
    window.getSelection()?.addRange(range);
    fireEvent.mouseUp(window);
    return within(view.getByRole("toolbar"));
  };
  fireEvent.click(select().getByText(t("md.quote")));
  expect(useComposer.getState().drafts[sessionId].text).toBe("草稿\n\n> 一段话\n\n");
  fireEvent.click(select().getByText(t("md.ask_btw")));
  expect(useBtw.getState().drafts[sessionId]).toBe("旁路\n\n> 一段话\n\n");
  expect(useUi.getState().focusBtw).toBe(sessionId);
  expect(ask).not.toHaveBeenCalled();
  fireEvent.click(select().getByText(t("pr.annotate")));
  expect(annotate).toHaveBeenCalledWith({ startLine: 3, endLine: 3 }, "一段话");
});
