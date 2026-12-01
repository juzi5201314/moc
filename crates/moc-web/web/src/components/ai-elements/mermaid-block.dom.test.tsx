import { fireEvent, render, waitFor, within } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { MessageResponse } from "./message";
import type { MermaidDiagram } from "./mermaid-render";

const SOURCE = "flowchart TD\n  A-->B";
const RENDERED: MermaidDiagram = {
  id: "rendered",
  svg: '<svg id="rendered" viewBox="0 0 200 100"><style>#rendered .node{fill:red}</style><g class="node"><text>A</text></g></svg>',
  width: 200,
  height: 100,
};

// jsdom 没有布局，mermaid 画不出图；只替换渲染入口，id 改写等逻辑走真实实现。
vi.mock("./mermaid-render", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./mermaid-render")>()),
  peekMermaid: () => undefined,
  renderMermaid: () => Promise.resolve(RENDERED),
}));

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
  expect(inline.id).not.toBe(RENDERED.id);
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
