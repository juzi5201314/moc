import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useGlobalShortcuts } from "@/lib/shortcuts";
import type { ToolBlock } from "@/lib/transcript-model";
import { usePrefs } from "@/store/prefs";
import { ActivityGroup } from "./activity";

it("execute 生成时简略可见，原位执行后保留单条展开", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const code = Array.from({ length: 10 }, (_, i) => `const n${i} = ${i};`).join("\n");
  const draft = tool("execute", {
    status: "generating",
    arguments: "",
    preview: { target: "", summary: "检查代码", body: code, language: null, truncated: false },
  });
  const view = render(<ActivityGroup blocks={[draft]} live sessionId="preview" />);
  expect(view.getByText("Generating")).toBeTruthy();
  expect(view.container.textContent).toContain("const n9");
  expect(view.container.textContent).not.toContain("const n0");
  const toggle = view.getByRole("button", { name: /检查代码/ });
  expect(toggle.getAttribute("title")).toBe("检查代码");
  fireEvent.click(toggle);
  expect(view.container.textContent).toContain("const n0");
  view.rerender(
    <ActivityGroup
      blocks={[
        {
          ...draft,
          status: "running",
          preview: undefined,
          arguments: JSON.stringify({ code, description: "检查代码" }),
        },
      ]}
      live
      sessionId="preview"
    />,
  );
  expect(view.queryByText("Generating")).toBeNull();
  expect(view.container.textContent).toContain("const n0");
});

const originalDetail = usePrefs.getState().toolDetail;
const originalThinkingDetail = usePrefs.getState().thinkingDetail;
afterEach(() =>
  usePrefs.setState({ toolDetail: originalDetail, thinkingDetail: originalThinkingDetail }),
);

function Shortcuts() {
  useGlobalShortcuts();
  return null;
}

function tool(name: string, extra: Partial<ToolBlock> = {}): ToolBlock {
  return {
    kind: "tool",
    id: name,
    toolCallId: name,
    name,
    arguments: "{}",
    status: "completed",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...extra,
  };
}

it("各档直接显示读取和搜索警告，不暴露原始正文或标题警告标记", () => {
  const notice = "[… 2048 bytes omitted; full output: artifact://large]";
  for (const level of ["hidden", "brief", "full"] as const) {
    usePrefs.setState({ toolDetail: level });
    const blocks = ["read", "grep", "find", "skill", "clm_context", "stop_agent"].map((name) =>
      tool(name, { result: `secret-body\n${notice}`, arguments: '{"path":"a.rs"}' }),
    );
    blocks.splice(
      1,
      0,
      tool("read", {
        id: "read-2",
        toolCallId: "read-2",
        batchId: "b",
        result: `secret-body\n${notice}`,
      }),
    );
    blocks[0].batchId = "b";
    const view = render(<ActivityGroup blocks={blocks} live={false} sessionId="summary" />);
    expect(view.queryByText(/secret-body/)).toBeNull();
    expect(view.getAllByText(notice)).toHaveLength(blocks.length);
    expect(view.queryByText(/有提示|有警告/)).toBeNull();
    for (const button of view.getAllByRole("button")) {
      expect(button.textContent).not.toContain(notice);
    }
    expect(view.queryByText(/secret-body/)).toBeNull();
    view.unmount();
  }
});

it("网页摘要逐页保留标题、估算 token、截断和部分失败，错误调用仍可查看", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const result = `Web fetch summary: ${JSON.stringify([
    { url: "https://a.test", title: "Rust 文档", tokens: 1234, truncated: true },
    { url: "https://b.test", error: "HTTP 403" },
  ])}\n\nsecret-page-body`;
  const view = render(
    <ActivityGroup
      blocks={[
        tool("web_fetch", { arguments: '{"urls":["https://a.test","https://b.test"]}', result }),
        tool("read", { result: "文件不存在\n错误详情", status: "error", isError: true }),
      ]}
      live={false}
      sessionId="summary"
    />,
  );
  expect(view.getByText("Rust 文档")).toBeTruthy();
  expect(view.getByText(/~1,234 tokens/)).toBeTruthy();
  expect(view.getByText("Warning: content truncated")).toBeTruthy();
  expect(view.getByText("Fetch failed: HTTP 403")).toBeTruthy();
  expect(view.queryByText(/secret-page-body/)).toBeNull();
  expect(view.getByText("文件不存在")).toBeTruthy();
  fireEvent.click(view.getByRole("button", { name: /Read/ }));
  expect(view.getByText(/错误详情/)).toBeTruthy();
  view.unmount();
});

it("子代理简略档显示任务与报告而不是回执，批量任务分别排版", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const long =
    "**检查边界**\n\n- 核对错误路径\n- 核对取消路径\n- 核对缓存\n- 核对结果\nsecret-tail";
  const view = render(
    <ActivityGroup
      blocks={[
        tool("spawn_agent", {
          arguments: JSON.stringify({
            tasks: [
              { title: "探索解析器", task: long, role: "scout" },
              { title: "探索渲染器", task: "检查布局", role: "scout" },
            ],
          }),
          result: "secret-receipt",
        }),
        tool("yield", { arguments: JSON.stringify({ report: long }), result: "secret-receipt" }),
      ]}
      live={false}
      sessionId="summary"
    />,
  );
  expect(view.getByText("探索解析器")).toBeTruthy();
  expect(view.getByText("探索渲染器")).toBeTruthy();
  expect(view.getAllByText("检查边界")).toHaveLength(2);
  expect(view.queryByText(/secret-tail|secret-receipt/)).toBeNull();
  for (const button of view.getAllByRole("button"))
    expect((button as HTMLButtonElement).disabled).toBe(true);
  view.unmount();
});

it("可折叠行的标题钉在滚动容器顶部，嵌套子工具与状态行不钉", () => {
  // 隐藏档正文完全收起，点击标题展开才有正文——顺带验证钉住后点击仍走原折叠路径。
  usePrefs.setState({ toolDetail: "hidden" });
  const view = render(
    <ActivityGroup
      blocks={[
        { kind: "reasoning", id: "r1", text: "长思考\n".repeat(50) },
        tool("bash", {
          arguments: '{"command":"ls"}',
          result: "secret-out",
          children: [
            tool("read", {
              id: "c1",
              toolCallId: "c1",
              arguments: '{"path":"a.rs"}',
              result: "x",
            }),
          ],
        }),
        { kind: "status", id: "s1", tone: "info", text: "就绪" },
      ]}
      live={false}
      sessionId="s"
    />,
  );
  // 顶层可折叠行钉住；点击仍走原有折叠路径。
  const thinking = view.getByRole("button", { name: /Thought/ });
  expect(thinking.parentElement?.className).toContain("sticky");
  const bash = view.getByRole("button", { name: /ls/ });
  expect(bash.parentElement?.className).toContain("sticky");
  const nested = view.getByRole("button", { name: /Read a\.rs/ });
  expect(nested.parentElement?.className).not.toContain("sticky");
  expect(nested.parentElement?.querySelector("button button")).toBeNull();
  const status = view.getByRole("button", { name: /就绪/ });
  expect(status.parentElement?.className).not.toContain("sticky");
  expect((status as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(bash);
  expect(view.getByText(/secret-out/)).toBeTruthy();
  view.unmount();
});

it("Ctrl+O 只切换隐藏和简略，点击展开只影响当前工具且会被全局切换收回", () => {
  usePrefs.setState({ toolDetail: "hidden" });
  const output = Array.from({ length: 12 }, (_, index) => `日志-${index}`).join("\n");
  const view = render(
    <>
      <Shortcuts />
      <ActivityGroup
        blocks={[
          tool("bash", {
            arguments: '{"description":"检查构建","command":"build"}',
            result: output,
          }),
          tool("read", { arguments: '{"path":"src/a.rs"}', result: "源码不可见" }),
          tool("web_fetch", {
            arguments: '{"urls":["https://example.com"]}',
            result:
              'Web fetch summary: [{"url":"https://example.com","title":"网页详情","tokens":12}]',
          }),
          tool("spawn_agent", {
            arguments: '{"title":"检查任务","task":"任务正文"}',
            result: "回执",
          }),
        ]}
        live={false}
        sessionId="two-presets"
      />
    </>,
  );
  expect(view.queryByText(/日志-0|网页详情|任务正文|源码不可见/)).toBeNull();
  const toggle = () => fireEvent.keyDown(window, { code: "KeyO", ctrlKey: true });
  toggle();
  expect(usePrefs.getState().toolDetail).toBe("brief");
  expect(view.getByText("日志-11")).toBeTruthy();
  expect(view.queryByText("日志-0")).toBeNull();
  expect(view.getByText("网页详情")).toBeTruthy();
  expect(view.queryByText("源码不可见")).toBeNull();
  fireEvent.click(view.getByRole("button", { name: /检查构建/ }));
  expect(view.getByText(/日志-0/)).toBeTruthy();
  toggle();
  expect(usePrefs.getState().toolDetail).toBe("hidden");
  expect(view.queryByText(/日志-0|网页详情|任务正文/)).toBeNull();
  toggle();
  expect(usePrefs.getState().toolDetail).toBe("brief");
  expect(view.queryByText("日志-0")).toBeNull();
  view.unmount();
});

it("todo 简略档保留已完成项，跨阶段超过五项时只显示前三项和后两项", () => {
  for (const count of [4, 5, 6, 10]) {
    usePrefs.setState({ toolDetail: "brief" });
    const result = Array.from(
      { length: count },
      (_, index) => `阶段${index}\n  [x] 任务${index}\n`,
    ).join("");
    const view = render(
      <ActivityGroup
        blocks={[tool("todo", { arguments: '{"op":"done"}', result })]}
        live={false}
        sessionId="todo-preview"
      />,
    );
    for (let index = 0; index < count; index++) {
      expect(Boolean(view.queryByText(`任务${index}`))).toBe(
        count <= 5 || index < 3 || index >= count - 2,
      );
    }
    expect(Boolean(view.queryByText(`... ${count - 5} items omitted`))).toBe(count > 5);
    fireEvent.click(view.getByRole("button"));
    for (let index = 0; index < count; index++) {
      expect(view.getByText(`任务${index}`)).toBeTruthy();
    }
    expect(view.queryByText(/items omitted/)).toBeNull();
    view.unmount();
  }
});

it("bash 中段归档提示在隐藏和简略档都可见，且不会被重复展示", () => {
  const notice = "[… 4096 bytes omitted; full output: artifact://build]";
  for (const level of ["hidden", "brief"] as const) {
    usePrefs.setState({ toolDetail: level });
    const result = `开始\n${notice}\n${Array.from({ length: 10 }, (_, index) => `日志${index}`).join("\n")}`;
    const view = render(
      <ActivityGroup blocks={[tool("bash", { result })]} live={false} sessionId="warnings" />,
    );
    expect(view.getAllByText(notice)).toHaveLength(1);
    expect(view.queryByText(/有提示|有警告/)).toBeNull();
    view.unmount();
  }
});

it("分页续读提示用中性灰阶，截断与锚点撤销仍用警告色", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const paging = "[Showing lines 1-300 of 869. Use offset=301 to continue.]";
  const budgetCut =
    "[Showing lines 1-120 of 869; byte budget truncated the 300-line page. Use offset=121 to continue.]";
  const revoked =
    "[Output truncated; edit anchors from reads/greps in this execute call were revoked. Re-read files directly before editing.]";
  const view = render(
    <ActivityGroup
      blocks={[
        tool("read", {
          id: "r-page",
          arguments: '{"path":"a.ts"}',
          result: `[a.ts#1A2B]\n1│x\n${paging}`,
        }),
        tool("read", {
          id: "r-cut",
          arguments: '{"path":"b.ts"}',
          result: `[b.ts#1A2B]\n1│x\n${budgetCut}`,
        }),
        tool("execute", {
          id: "e-cut",
          arguments: '{"description":"batch"}',
          result: `out\n${revoked}`,
        }),
      ]}
      live={false}
      sessionId="notice-tones"
    />,
  );
  expect(view.getByText(paging).className).toContain("text-text-tertiary");
  expect(view.getByText(paging).className).not.toContain("text-warn");
  expect(view.getByText(budgetCut).className).toContain("text-warn");
  expect(view.getByText(revoked).className).toContain("text-warn");
  view.unmount();
});

it("工具名、思考行耗时与 token、毫秒级耗时和重定向样式与 TUI 对齐", async () => {
  usePrefs.setState({ toolDetail: "brief", thinkingDetail: "hidden" });
  const view = render(
    <ActivityGroup
      blocks={[
        {
          kind: "reasoning",
          id: "r1",
          text: "先查实现",
          durationMs: 1200,
          tokens: 420,
        },
        { kind: "reasoning", id: "r-old", text: "旧会话思考" },
        tool("bash", {
          id: "b1",
          arguments: '{"command":"cargo test"}',
          result: "ok",
          durationMs: 161,
        }),
        tool("mcp__fs__read_file", {
          id: "m1",
          arguments: '{"path":"a.rs"}',
          result: "ok",
        }),
        tool("read", { id: "rd1", toolCallId: "rd1", batchId: "b", arguments: '{"path":"a.ts"}' }),
        tool("read", { id: "rd2", toolCallId: "rd2", batchId: "b", arguments: '{"path":"b.ts"}' }),
        tool("bash", {
          id: "pb",
          status: "error",
          isError: true,
          arguments: '{"command":"cat a.rs"}',
          result: '[E_PREFER_BUILTIN] Use read instead\n- read {"path":"a.rs"}',
        }),
        {
          kind: "bash",
          id: "ub1",
          command: "ls",
          excludeFromContext: true,
          output: "a.rs",
          atMs: 1,
        },
        {
          kind: "agent-message",
          id: "am1",
          from: "Scout",
          delivery: "injected",
          body: "found it",
          atMs: 2,
        },
      ]}
      live={false}
      sessionId="tui-parity"
    />,
  );
  expect(view.getByText("Thought for 1.2s")).toBeTruthy();
  expect(view.getByText("· 420 tokens")).toBeTruthy();
  expect(view.container.textContent).not.toContain("t/s");
  expect(view.getByText("Thought")).toBeTruthy();
  expect(view.getAllByText("Bash")).toHaveLength(2);
  expect(view.getByText("161ms")).toBeTruthy();
  expect(view.getByText("mcp__fs__read_file")).toBeTruthy();
  expect(view.getByText("Read (2)")).toBeTruthy();
  expect(view.getByText("!! Bash · excluded from context")).toBeTruthy();
  expect(view.getByText("IRC")).toBeTruthy();
  expect(view.getByText("◀ Scout")).toBeTruthy();
  expect(view.getByText("injected")).toBeTruthy();
  // [E_PREFER_BUILTIN] 标题使用警告色而非 destructive 红，并展示导流小提示与 Tooltip 降级文案
  const pbButton = view.getByRole("button", { name: /Bash cat a\.rs/ });
  expect(pbButton.parentElement?.innerHTML).toContain("text-warn");
  expect(pbButton.parentElement?.innerHTML).not.toContain("text-destructive");
  const hint = pbButton.parentElement?.querySelector<HTMLElement>("[data-forward-hint]");
  expect(hint?.textContent).toBe("Read");
  expect(hint?.getAttribute("title")).toBe("Forward to Read");
  view.unmount();

  // 挂载 TooltipProvider 时悬停导流提示展示简短 Radix Tooltip，不重复原生 title
  const withTooltip = render(
    <TooltipProvider delayDuration={0}>
      <ActivityGroup
        blocks={[
          tool("bash", {
            id: "pb-tip",
            status: "error",
            isError: true,
            arguments: '{"command":"cat a.rs"}',
            result: '[E_PREFER_BUILTIN] Use read instead\n- read {"path":"a.rs"}',
          }),
        ]}
        live={false}
        sessionId="pb-tip"
      />
    </TooltipProvider>,
  );
  const trigger = withTooltip.container.querySelector<HTMLElement>("[data-forward-hint]");
  expect(trigger).not.toBeNull();
  expect(trigger?.getAttribute("title")).toBeNull();
  if (trigger) fireEvent.pointerMove(trigger);
  await waitFor(() => {
    expect(document.body.querySelector('[data-slot="tooltip-content"]')?.textContent).toBe(
      "Forward to Read",
    );
  });
  withTooltip.unmount();
});
