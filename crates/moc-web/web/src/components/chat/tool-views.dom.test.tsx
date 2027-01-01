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
  "[E_PREFER_BUILTIN] Command was NOT executed (no files were modified). This bash command only reads, searches, lists, or edits workspace files; use built-in tools instead:\n" +
  '- edit {"path":"src/a.rs"} (instead of sed -i: read the file, then edit the anchored lines)';

function bashTool(result: string, ok = false): ToolBlock {
  return {
    kind: "tool",
    id: "b1",
    toolCallId: "b1",
    name: "bash",
    arguments: JSON.stringify({ command: "sed -i 's/a/b/' src/a.rs" }),
    status: ok ? "completed" : "error",
    result,
    isError: !ok,
    images: [],
    children: [],
    awaitingPermission: false,
  };
}

it.each([
  ["bash", "brief"],
  ["bash", "full"],
  ["wait_agent", "brief"],
  ["job", "full"],
] as const)("%s 的 %s 档原始输出保留列对齐，多行共用一个横向滚动区", (name, level) => {
  const line = `A  ${"x".repeat(256)}  B`;
  const result = `${line}\nC  D`;
  const tool = { ...bashTool(result, true), name };
  const { container } = render(<div>{toolBody(tool, level, () => {})}</div>);
  const outputs = container.querySelectorAll(".overflow-auto.whitespace-pre");
  expect(Array.from(outputs, (node) => node.textContent)).toContain(result);
});

it("「内置工具优先」写改拦截常态不铺 raw 内容，展开只展示本地化摘要且剥离 JSON", () => {
  for (const level of ["hidden", "brief"] as const) {
    const { container, unmount } = render(
      <div>{toolBody(bashTool(preferBuiltinResult), level, () => {})}</div>,
    );
    expect(container.textContent ?? "", `${level} 档不应铺开正文`).toBe("");
    unmount();
  }
  const { container } = render(
    <div>{toolBody(bashTool(preferBuiltinResult), "full", () => {})}</div>,
  );
  const text = container.textContent ?? "";
  expect(text).toContain("sed -i 's/a/b/' src/a.rs");
  expect(text).toContain("未执行此命令，已提示改用内置工具：Edit (src/a.rs)");
  expect(text).not.toContain("[E_PREFER_BUILTIN]");
  expect(text).not.toContain("use built-in tools instead");
  expect(text).not.toContain('{"path":"src/a.rs"}');
  expect(container.querySelector(".text-destructive")).toBeNull();
  expect(container.querySelector(".text-warn")).not.toBeNull();
});

it("只读透明转发简略档不铺原始正文，展开态剥离给模型看的提醒行", () => {
  const forwarded = bashTool("src/a.rs\n[Forwarded to grep; call grep directly next time]", true);
  for (const level of ["hidden", "brief"] as const) {
    const { container, unmount } = render(<div>{toolBody(forwarded, level, () => {})}</div>);
    expect(container.textContent ?? "", `${level} 档不铺原始正文`).toBe("");
    unmount();
  }
  const { container } = render(<div>{toolBody(forwarded, "full", () => {})}</div>);
  const text = container.textContent ?? "";
  expect(text).toContain("src/a.rs");
  expect(text).not.toContain("[Forwarded to grep");
});

it("普通 bash 错误按失败收敛：隐藏与简略档不铺正文，完整档原文标红", () => {
  for (const level of ["hidden", "brief"] as const) {
    const { container, unmount } = render(
      <div>{toolBody(bashTool("sed: error"), level, () => {})}</div>,
    );
    expect(container.textContent ?? "", `${level} 档不铺原始错误`).toBe("");
    unmount();
  }
  const { container } = render(<div>{toolBody(bashTool("sed: error"), "full", () => {})}</div>);
  expect(container.textContent).toContain("sed: error");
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
  const badge = container.querySelector<HTMLElement>('[data-hint-badge="warn"]');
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
  const deduped = container.querySelector<HTMLElement>('[data-hint-badge="warn"]');
  expect(deduped).not.toBeNull();
  expect(deduped?.getAttribute("aria-label")).not.toContain("16 行");
  expect(deduped?.getAttribute("aria-label")).toContain("扫描未完成");
});
