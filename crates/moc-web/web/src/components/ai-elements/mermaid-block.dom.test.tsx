import { act, fireEvent, render, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { PlanReview } from "@/components/plan/plan-review";
import { TooltipProvider } from "@/components/ui/tooltip";
import { MessageResponse } from "./message";
import { peekMermaid, renderMermaid } from "./mermaid-render";

const SOURCE = "flowchart TD\n  A-->B";
const initializeMock = vi.fn();
const renderMock = vi.fn(async (id: string, _code: string) => ({
  svg: `<svg id="${id}" viewBox="0 0 200 100"><style>#${id} .node{fill:red}</style><g class="node"><text>A</text></g></svg>`,
}));

// jsdom 没有布局，mermaid 画不出图；只替换底层 mermaid 模块，完整走过渲染队列、缓存与 id 改写。
vi.mock("mermaid", () => ({
  default: {
    initialize: (...args: unknown[]) => initializeMock(...args),
    render: (id: string, code: string) => renderMock(id, code),
  },
}));

beforeEach(() => {
  document.documentElement.classList.remove("dark");
  initializeMock.mockClear();
  renderMock.mockReset();
  renderMock.mockImplementation(async (id: string) => ({
    svg: `<svg id="${id}" viewBox="0 0 200 100"><style>#${id} .node{fill:red}</style><g class="node"><text>A</text></g></svg>`,
  }));
});

it("mermaid 内联出静态图，点击打开全屏预览，预览可复制源码", async () => {
  const writeText = vi.fn(() => Promise.resolve());
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const view = render(
    <TooltipProvider>
      <MessageResponse>{`\`\`\`mermaid\n${SOURCE}\n\`\`\``}</MessageResponse>
    </TooltipProvider>,
  );

  const inline = await waitFor(() => {
    const svg = view.container.querySelector<SVGSVGElement>('[data-streamdown="mermaid"] svg');
    expect(svg).not.toBeNull();
    return svg as SVGSVGElement;
  });
  // 内联图换成独立 id，内嵌样式的选择器跟着改写。
  const renderedId = renderMock.mock.calls[0]?.[0];
  expect(inline.id).toBeTruthy();
  expect(inline.id).not.toBe(renderedId);
  expect(inline.querySelector("style")?.textContent).toBe(`#${inline.id} .node{fill:red}`);

  fireEvent.click(inline);
  const dialog = await view.findByRole("dialog", { name: "Diagram" });
  const preview = dialog.querySelector<SVGSVGElement>('[data-slot="zoom-preview-stage"] svg');
  expect(preview?.id).toBeTruthy();
  expect(preview?.id).not.toBe(inline.id);
  expect(within(dialog).getByRole("button", { name: "Copy as PNG" })).toBeTruthy();

  fireEvent.click(within(dialog).getByRole("button", { name: "Copy source" }));
  expect(writeText).toHaveBeenCalledTimes(1);
  expect(String(writeText.mock.calls[0]?.at(0)).trim()).toBe(SOURCE);
});

it("纵向长图按自然尺寸跟随 --moc-font-scale 自适应，不被视口高度压窄且剥离根 svg max-width", async () => {
  const tallCode = "sequenceDiagram\n  A->>B: long";
  renderMock.mockResolvedValueOnce({
    svg: `<svg id="mmd-tall" width="100%" style="max-width: 600px; background: transparent;" viewBox="0 0 600 1200"><g /></svg>`,
  });
  const view = render(
    <TooltipProvider>
      <MessageResponse>{`\`\`\`mermaid\n${tallCode}\n\`\`\``}</MessageResponse>
    </TooltipProvider>,
  );

  const wrapper = await waitFor(() => {
    const el = view.container.querySelector<HTMLElement>('[data-streamdown="mermaid"]');
    expect(el).not.toBeNull();
    return el as HTMLElement;
  });
  expect(wrapper.style.width).toBe("calc(600px * var(--moc-font-scale, 1))");
  expect(wrapper.style.maxWidth).toBe("100%");

  const svg = wrapper.querySelector<SVGSVGElement>("svg");
  expect(svg?.getAttribute("style")).not.toContain("max-width");
  expect(svg?.getAttribute("style")).toContain("background: transparent");
  view.unmount();
});

it("计划审阅只渲染 Mermaid 围栏，保留块级批注行号和 Source 原文", async () => {
  const code = "flowchart TD\n  A[检查权限] -->|允许| B[执行]";
  const plan = {
    plan_id: "plan-diagram",
    title: "权限检查",
    path: "local://plan-diagram.md",
    markdown: [
      "# 权限检查",
      "",
      "```mermaid",
      code,
      "```",
      "",
      "```text",
      "flowchart TD",
      "```",
    ].join("\n"),
    version: 1,
    status: "submitted" as const,
  };
  const view = render(
    <PlanReview
      sessionId="diagram"
      plan={plan}
      onAction={vi.fn()}
      busy={false}
      actionError={null}
    />,
    { wrapper: TooltipProvider },
  );

  const block = view
    .getByRole("button", { name: "Annotate lines 3-6" })
    .closest(".moc-plan-block");
  await waitFor(() => {
    expect(block?.querySelector('[data-streamdown="mermaid"] svg')).toBeTruthy();
  });
  expect(renderMock).toHaveBeenCalledWith(expect.any(String), code);
  expect(view.container.querySelector("pre")?.textContent).toBe("flowchart TD");

  fireEvent.click(view.getByRole("button", { name: "Source" }));
  expect(view.container.querySelector('[data-streamdown="mermaid"]')).toBeNull();
  expect(view.getByText("```mermaid")).toBeTruthy();
  expect(view.getByText("A[检查权限] -->|允许| B[执行]")).toBeTruthy();
  view.unmount();
});

it("Mermaid 流式合并更新，语句不完整时保留上一帧，闭合后立即绘制最终图", async () => {
  const source = "flowchart LR\n  Start-->One";
  const message = (code: string) => (
    <MessageResponse isAnimating>{`\`\`\`mermaid\n${code}`}</MessageResponse>
  );
  const view = render(message(source));
  const figure = () => view.container.querySelector('[data-streamdown="mermaid"] svg');
  await waitFor(() => expect(figure()).not.toBeNull());
  const first = figure();
  expect(view.container.querySelector("pre, button")).toBeNull();
  const pending = `${source}\n  One-->`;
  renderMock.mockRejectedValueOnce(new Error("incomplete"));
  view.rerender(message(`${source}\n  O`));
  view.rerender(message(pending));
  await waitFor(() => expect(renderMock).toHaveBeenCalledTimes(2));
  expect(renderMock.mock.calls[1][1].trim()).toBe(pending);
  expect(figure()).toBe(first);
  expect(view.container.querySelector("pre, .moc-mermaid-fallback")).toBeNull();

  const more = `${pending}Two`;
  renderMock.mockImplementationOnce(async (id) => ({
    svg: `<svg id="${id}" viewBox="0 0 200 100"><text>Two</text></svg>`,
  }));
  view.rerender(message(more));
  await waitFor(() => expect(figure()?.textContent).toContain("Two"));
  const final = `${more}\n  Two-->Done`;
  view.rerender(message(`${final}\n\`\`\``));
  await waitFor(() => expect(renderMock).toHaveBeenCalledTimes(4));
  expect(renderMock.mock.calls.at(-1)?.[1].trim()).toBe(final);
  expect(view.getByRole("button", { name: "Expand" })).toBeTruthy();
  view.unmount();
});

it("慢布局只保留最新输入，关闭围栏后不再显示过时的预览结果", async () => {
  const source = "sequenceDiagram\n  A->>B: first";
  const message = (suffix: string) => (
    <MessageResponse isAnimating>{`\`\`\`mermaid\n${source}${suffix}`}</MessageResponse>
  );
  const delayed = Promise.withResolvers<{ svg: string }>();
  renderMock.mockReturnValueOnce(delayed.promise);
  const view = render(message(""));
  await waitFor(() => expect(renderMock).toHaveBeenCalledTimes(1));
  view.rerender(message("\n  B-->>A: second"));
  await act(() => new Promise<void>((resolve) => setTimeout(resolve, 150)));
  view.rerender(message("\n  B-->>A: second\n  A->>B: last\n```"));
  delayed.resolve({ svg: '<svg viewBox="0 0 20 20"><text>old</text></svg>' });
  await waitFor(() => expect(view.container.querySelector(".node")).not.toBeNull());
  expect(renderMock).toHaveBeenCalledTimes(2);
  expect(renderMock.mock.calls[1][1]).toContain("last");
  expect(view.container.textContent).not.toContain("old");
  view.unmount();
});

it("mermaid 解析失败只在围栏闭合后回退为无行号源码块，不画红框", async () => {
  renderMock.mockRejectedValueOnce(new Error("syntax error"));
  const streaming = render(
    <MessageResponse isAnimating>{"```mermaid\nflowchart TD\n  A-->"}</MessageResponse>,
  );
  await waitFor(() => expect(renderMock).toHaveBeenCalledTimes(1));
  expect(streaming.container.querySelector("pre, .moc-mermaid-fallback")).toBeNull();
  expect(streaming.container.querySelector('[class*="counter(line)"]')).toBeNull();
  renderMock.mockRejectedValueOnce(new Error("incomplete"));
  streaming.rerender(
    <MessageResponse isAnimating>{"```mermaid\nflowchart TD\n  A-->Next\n  Next-->"}</MessageResponse>,
  );
  await waitFor(() => expect(streaming.container.querySelector(".node")).not.toBeNull());
  expect(renderMock.mock.calls.at(-1)?.[1]).toBe("flowchart TD\n  A-->Next");
  streaming.unmount();
  renderMock.mockRejectedValueOnce(new Error("syntax error"));
  const failed = render(<MessageResponse>{"```mermaid\nbroken diagram\n```"}</MessageResponse>);
  await waitFor(() => {
    expect(failed.container.querySelector(".moc-mermaid-fallback")).not.toBeNull();
  });
  expect(failed.container.querySelector('[class*="counter(line)"]')).toBeNull();
  expect(failed.container.querySelector(".bg-red-50")).toBeNull();
  expect(failed.container.textContent).toContain("broken diagram");
  failed.unmount();
});

it("等待字体加载期间切主题时丢弃旧主题任务，不把错色写入缓存", async () => {
  let resolveFonts!: () => void;
  let markLoadStarted!: () => void;
  const fontsReady = new Promise<void>((resolve) => {
    resolveFonts = resolve;
  });
  const loadStarted = new Promise<void>((resolve) => {
    markLoadStarted = resolve;
  });
  const loadFonts = vi.fn(() => {
    markLoadStarted();
    return fontsReady;
  });
  const originalFonts = Object.getOwnPropertyDescriptor(document, "fonts");
  Object.defineProperty(document, "fonts", {
    configurable: true,
    value: { load: loadFonts },
  });

  try {
    const code = "flowchart LR\n  Race-->Theme";
    const task = renderMermaid(code, false);
    // 确认已通过首轮主题检查并停在 fonts.load，再切换深浅色触发竞态窗口。
    await loadStarted;
    expect(loadFonts).toHaveBeenCalledTimes(1);
    document.documentElement.classList.add("dark");
    resolveFonts();

    expect(await task).toBeNull();
    expect(initializeMock).not.toHaveBeenCalled();
    expect(renderMock).not.toHaveBeenCalled();
    expect(peekMermaid(code, false)).toBeUndefined();
  } finally {
    if (originalFonts) Object.defineProperty(document, "fonts", originalFonts);
    else delete (document as { fonts?: unknown }).fonts;
  }
});
