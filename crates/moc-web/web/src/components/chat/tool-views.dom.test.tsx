import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it } from "vitest";
import { useI18n } from "@/lib/i18n";
import type { ToolBlock } from "@/lib/transcript-model";
import { ActivityGroup } from "./activity";
import { NoticeScope, toolBody } from "./tool-views";

const initialLocale = useI18n.getState().locale;
beforeEach(() => useI18n.setState({ locale: "zh" }));
afterEach(() => {
  cleanup();
  useI18n.setState({ locale: initialLocale });
});

const preferBuiltinResult =
  "[E_PREFER_BUILTIN] This bash command only reads, searches, lists, or edits workspace files; use built-in tools instead:\n" +
  '- edit {"path":"src/a.rs"} (instead of sed -i: read the file, then edit the anchored lines)';

function bashTool(result: string): ToolBlock {
  return {
    kind: "tool",
    id: "b1",
    toolCallId: "b1",
    name: "bash",
    arguments: JSON.stringify({ command: "sed -i 's/a/b/' src/a.rs" }),
    status: "error",
    result,
    isError: true,
    images: [],
    children: [],
    awaitingPermission: false,
  };
}

it("「内置工具优先」拒绝按建议而非失败展示，说明与建议都不丢", () => {
  for (const level of ["full", "brief"] as const) {
    const { container, unmount } = render(
      <div>{toolBody(bashTool(preferBuiltinResult), level, () => {})}</div>,
    );
    const text = container.textContent ?? "";
    expect(text, `${level} 档要有说明句`).toContain("use built-in tools instead");
    expect(text, `${level} 档不展示错误码前缀`).not.toContain("[E_PREFER_BUILTIN]");
    expect(text, `${level} 档要有等价调用建议`).toContain('{"path":"src/a.rs"}');
    expect(container.querySelector(".text-destructive"), `${level} 档不能用失败红`).toBeNull();
    expect(container.querySelector(".text-warn"), `${level} 档说明句用警告色`).not.toBeNull();
    unmount();
  }
});

it("普通 bash 错误仍按失败渲染", () => {
  const { container } = render(<div>{toolBody(bashTool("sed: error"), "full", () => {})}</div>);
  expect(container.querySelector(".text-destructive")).not.toBeNull();
});

it("长行省略不打断工具下方，聚合到右侧警告徽标并在父子嵌套时去重", async () => {
  const result = Array.from(
    { length: 16 },
    (_, i) =>
      `[Line ${100 + i} is 9 KB; content omitted; read with offset=${100 + i}, limit=1, byte_offset=0]`,
  ).join("\n");
  const readTool: ToolBlock = {
    ...bashTool(result),
    id: "r-long",
    toolCallId: "r-long",
    name: "read",
    arguments: '{"path":"big.json"}',
    status: "completed",
    isError: false,
  };
  const unique = "[Scan incomplete (time limit)]";
  // toolBody 在 hidden / brief 档不再渲染下方通知块
  const bodyView = render(<NoticeScope>{toolBody(readTool, "hidden", () => {})}</NoticeScope>);
  expect(bodyView.container.textContent).toBe("");
  bodyView.unmount();

  // 在完整活动行里，16 条长行省略聚合成尾注静默警告图标，且父结果包含的相同通知不重复
  const { container, rerender } = render(
    <NoticeScope>
      <ActivityGroup blocks={[readTool]} live={false} sessionId="omitted" />
    </NoticeScope>,
  );
  const badge = container.querySelector<HTMLElement>("[data-warn-badge]");
  expect(badge).not.toBeNull();
  expect(badge?.getAttribute("aria-label")).toContain("16 行内容过长已省略");
  if (badge) fireEvent.click(badge);
  await waitFor(() => {
    const content = document.body.querySelector('[data-slot="hover-card-content"]');
    expect(content?.textContent).toContain("16 行内容过长已省略");
    expect(content?.textContent).toContain("100, 101, 102…");
  });

  rerender(
    <NoticeScope result={result}>
      <ActivityGroup
        blocks={[{ ...readTool, result: `${result}\n${unique}` }]}
        live={false}
        sessionId="omitted"
      />
    </NoticeScope>,
  );
  const deduped = container.querySelector<HTMLElement>("[data-warn-badge]");
  expect(deduped).not.toBeNull();
  expect(deduped?.getAttribute("aria-label")).not.toContain("16 行");
  expect(deduped?.getAttribute("aria-label")).toContain("扫描未完成");
});
