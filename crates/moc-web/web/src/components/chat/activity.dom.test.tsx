import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { useGlobalShortcuts } from "@/lib/shortcuts";
import type { ToolBlock } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import { useFiles } from "@/store/files";
import { selectSessionPanel, usePanel } from "@/store/panel";
import { usePrefs } from "@/store/prefs";
import { useSketchModal } from "@/store/sketch";
import { ActivityGroup, tailThinkingMarkdown, turnDiffTotal } from "./activity";

beforeEach(() => {
  useI18n.setState({ locale: "en" });
});

it("execute 生成时简略档直接渲染计划子工具树而非原始代码，展开完整档看脚本并在原位执行后保留展开", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const code = Array.from({ length: 10 }, (_, i) => `const n${i} = ${i};`).join("\n");
  const draft = tool("execute", {
    status: "generating",
    arguments: "",
    preview: {
      target: "",
      summary: "检查代码",
      body: code,
      language: "javascript",
      truncated: false,
    },
    children: [
      tool("read", {
        id: "execute:planned:0",
        toolCallId: "execute:planned:0",
        status: "queued",
        planned: true,
        arguments: '{"path":"src/main.rs"}',
        preview: { target: "src/main.rs", summary: "", body: "", language: null, truncated: false },
      }),
    ],
  });
  const view = render(<ActivityGroup blocks={[draft]} live sessionId="preview" />);
  expect(view.getByText("Generating")).toBeTruthy();
  // 简略档直接呈现计划子调用，不吐滚动原始源码
  expect(view.container.textContent).toContain("main.rs");
  expect(view.container.textContent).not.toContain("const n9");
  expect(view.container.textContent).not.toContain("const n0");
  const toggle = view.getByRole("button", { name: /检查代码/ });
  expect(toggle.getAttribute("title")).toBe("检查代码");
  // 点开完整档后以带行号代码视图呈现脚本，并在原位切换至 running 后保留展开态
  fireEvent.click(toggle);
  expect(view.container.textContent).toContain("const n0");
  expect(view.container.textContent).toContain("const n9");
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

it("非代码工具流式预览不吐 raw JSON，write/edit/todo/yield/bash 直接按终态形态渲染且无缝衔接 running", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const writeDiff = {
    files: [
      {
        path: "src/out.ts",
        hunks: [
          {
            old_start: 1,
            new_start: 1,
            lines: [
              { kind: "insert" as const, old_no: null, new_no: 1, text: "const a = 1;" },
              { kind: "insert" as const, old_no: null, new_no: 2, text: "const b = 2;" },
            ],
          },
        ],
      },
    ],
    truncated: false,
  };
  const view = render(
    <ActivityGroup
      blocks={[
        tool("read", {
          id: "p1",
          toolCallId: "p1",
          batchId: "preview-batch:1",
          status: "generating",
          arguments: "",
          preview: {
            target: "src/a.rs",
            summary: "",
            body: '{"path":"src/a.rs"}',
            language: "json",
            truncated: false,
          },
        }),
        tool("read", {
          id: "p2",
          toolCallId: "p2",
          batchId: "preview-batch:1",
          status: "generating",
          arguments: "",
          preview: {
            target: "src/b.rs",
            summary: "",
            body: '{"path":"src/b.rs"}',
            language: "json",
            truncated: false,
          },
        }),
        tool("mcp__custom", {
          id: "p3",
          toolCallId: "p3",
          status: "generating",
          arguments: "",
          preview: {
            target: "search",
            summary: "",
            body: '{"query":"hello","scope":"all',
            language: "json",
            truncated: false,
          },
        }),
        tool("write", {
          id: "p4",
          toolCallId: "p4",
          status: "generating",
          arguments: "",
          preview: {
            target: "src/out.ts",
            summary: "",
            body: "",
            language: null,
            truncated: false,
            diff: writeDiff,
          },
        }),
        tool("todo", {
          id: "p5",
          toolCallId: "p5",
          status: "generating",
          arguments: "",
          preview: {
            target: "",
            summary: "init",
            body: "",
            language: null,
            truncated: false,
            todos: [{ phase: "Build", items: [{ task: "Stream diff card", status: "pending" }] }],
          },
        }),
        tool("yield", {
          id: "p6",
          toolCallId: "p6",
          status: "generating",
          arguments: "",
          preview: {
            target: "",
            summary: "",
            body: "",
            language: null,
            truncated: false,
            entries: [{ label: "", text: "Done auditing tools." }],
          },
        }),
      ]}
      live
      sessionId="no-raw-json"
    />,
  );
  // 连续 read 预览已提前合并为单行 Read 2 files，且不暴露原始 JSON 字符流
  expect(view.getByRole("button", { name: "Read 2 files" })).toBeTruthy();
  expect(view.container.textContent).not.toContain('{"path"');
  expect(view.container.textContent).not.toContain('{"query"');
  // write 预览直接渲染 DiffCard（带行号与短文件名）
  expect(view.getByText("out.ts")).toBeTruthy();
  expect(view.container.textContent).toContain("const a = 1;");
  expect(view.container.textContent).toContain("const b = 2;");
  // todo / yield 直接渲染终态任务树与报告摘要
  expect(view.container.textContent).toContain("Stream diff card");
  expect(view.container.textContent).toContain("Done auditing tools.");
  // 手动点开 MCP 工具后以结构化键值表呈现参数而非损坏 JSON
  fireEvent.click(view.getByRole("button", { name: /mcp__custom search/ }));
  expect(view.getByText("query")).toBeTruthy();
  expect(view.getByText("hello")).toBeTruthy();
  expect(view.getByText("all")).toBeTruthy();
  // write 进入 running（尚无权威 diff）时继续以同款 DiffCard 渲染，不闪空
  view.rerender(
    <ActivityGroup
      blocks={[
        tool("write", {
          id: "p4",
          toolCallId: "p4",
          status: "running",
          preview: undefined,
          arguments: JSON.stringify({ path: "src/out.ts", content: "const a = 1;\nconst b = 2;" }),
        }),
      ]}
      live
      sessionId="no-raw-json"
    />,
  );
  expect(view.container.textContent).toContain("const b = 2;");
  view.unmount();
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

it("工具截图逐张提供批注和绘图，第二张打开画板时保留所属会话和底图", () => {
  usePrefs.setState({ toolDetail: "full" });
  const images = [{ Url: "first.png" }, { Url: "second.png" }];
  const view = render(
    <ActivityGroup blocks={[tool("read", { images })]} live sessionId="tool-images" />,
    { wrapper: TooltipProvider },
  );
  try {
    expect(view.getAllByRole("button", { name: "Comment" })).toHaveLength(2);
    fireEvent.click(view.getAllByRole("button", { name: "Annotate" })[1]);
    expect(view.queryByRole("dialog")).toBeNull();
    expect(useSketchModal.getState().request).toMatchObject({
      sessionId: "tool-images",
      backgroundImage: { src: "second.png" },
      allowReplace: false,
    });
  } finally {
    view.unmount();
    useSketchModal.getState().close();
  }
});

it("各档警告收敛为尾注静默图标，不打断工具流或分组合并，悬停显示聚合摘要", async () => {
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
        arguments: '{"path":"b.rs"}',
      }),
    );
    blocks[0].batchId = "b";
    const view = render(<ActivityGroup blocks={blocks} live={false} sessionId="summary" />);
    expect(view.queryByText(/secret-body/)).toBeNull();
    // 同批次两个 read 即使含警告也照常合并为不带 (2) 的 Read 组，并显示精简摘要 2 files
    expect(view.queryByText("Read (2)")).toBeNull();
    expect(view.getAllByText("Read").length).toBeGreaterThanOrEqual(level === "full" ? 3 : 1);
    expect(view.getByText("2 files")).toBeTruthy();
    if (level === "full") {
      const branches = view.container.querySelectorAll<HTMLElement>("[data-tree-branch]");
      expect(Array.from(branches).map((el) => el.getAttribute("data-tree-branch"))).toEqual([
        "middle",
        "last",
      ]);
    }
    // 原始模型指令文本不应直接出现在工具下方
    expect(view.queryByText(notice)).toBeNull();
    const badges = view.container.querySelectorAll<HTMLElement>('[data-hint-badge="warn"]');
    // 折叠态由组头汇总 1 个图标（显示计数 2）+ 5 个独立工具 = 6；full 档展开后组头隐藏，由 2 个子行各自展示 = 7
    expect(badges.length).toBe(level === "full" ? 7 : 6);
    if (level !== "full") {
      expect(badges[0]?.textContent).toBe("2");
      fireEvent.click(badges[0]);
      await waitFor(() => {
        const content = document.body.querySelector('[data-slot="hover-card-content"]');
        expect(content?.textContent).toContain("2 warnings");
        expect(content?.textContent).toContain("a.rs");
        expect(content?.textContent).toContain("b.rs");
      });
      fireEvent.click(badges[0]);
    } else {
      expect(badges[0]?.textContent).toBe("");
    }
    // 点击单条警告图标弹出人类可读浮层（不含原始 artifact URI / 方括号原文）
    fireEvent.click(badges[badges.length - 1]);
    await waitFor(() => {
      const content = document.body.querySelector('[data-slot="hover-card-content"]');
      expect(content?.textContent).toContain("Output truncated (~2.0 KB omitted");
      expect(content?.textContent).not.toContain("artifact://large");
    });
    view.unmount();
  }
});

it("网页摘要逐页保留标题、估算 token、截断和部分失败，失败调用收敛为徽标并在浮层展示原文", async () => {
  usePrefs.setState({ toolDetail: "brief" });
  const result = `Web fetch summary: ${JSON.stringify([
    { url: "https://a.test", title: "Rust 文档", tokens: 1234, truncated: true },
    { url: "https://b.test", error: "HTTP 403" },
  ])}\n\nsecret-page-body`;
  const view = render(
    <ActivityGroup
      blocks={[
        tool("web_fetch", { arguments: '{"urls":["https://a.test","https://b.test"]}', result }),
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
  view.unmount();

  // 失败与警告同构：原始错误不再铺在工具下方，收进尾注后的失败徽标，浮层直接展示原文
  const raw = "文件不存在\n错误详情";
  for (const level of ["hidden", "brief", "full"] as const) {
    usePrefs.setState({ toolDetail: level });
    const failed = render(
      <ActivityGroup
        blocks={[tool("read", { result: raw, status: "error", isError: true })]}
        live={false}
        sessionId="summary"
      />,
    );
    expect(failed.container.textContent?.includes("错误详情"), level).toBe(level === "full");
    const badge = failed.container.querySelector<HTMLElement>('[data-hint-badge="error"]');
    expect(badge?.getAttribute("aria-label")).toBe("文件不存在");
    if (level === "brief") {
      // 点击行仍可展开完整原文
      fireEvent.click(failed.getByRole("button", { name: "Read" }));
      expect(failed.container.textContent).toContain("错误详情");
    }
    if (badge) fireEvent.click(badge);
    await waitFor(() => {
      expect(document.body.querySelector('[data-slot="hover-card-content"]')?.textContent).toBe(
        raw,
      );
    });
    failed.unmount();
  }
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

it("Execute 只合并连续分块，保留实时进度、展开明细与取消行", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const chunk = (start: number, end: number) => {
    const args = (byte_offset: number) =>
      JSON.stringify({ path: "dir/log", offset: 20, limit: 1, byte_offset });
    return tool("read", {
      id: `r${start}`,
      toolCallId: `r${start}`,
      arguments: args(start),
      result: `[dir/log]\n[Read-only line 20; byte_offset=${start}; total_bytes=12]\n中\n[Continue with read ${args(end)}]`,
    });
  };
  const reads = [chunk(0, 3), chunk(3, 6)];
  const pending = { ...chunk(6, 9), result: undefined };
  const activity = (status: "running" | "cancelled") => (
    <ActivityGroup
      blocks={[tool("execute", { children: [...reads, { ...pending, status }] })]}
      live={false}
      sessionId="s"
    />
  );
  const view = render(activity("running"));
  expect(view.getAllByRole("button", { name: /Read log:20/ })).toHaveLength(1);
  expect(view.getByText("6 B / 12 B")).toBeTruthy();
  view.rerender(activity("cancelled"));
  const rows = view.getAllByRole("button", { name: /Read log:20/ });
  expect(rows).toHaveLength(2);
  fireEvent.click(rows[0]);
  expect(view.getByText("3 B / 12 B")).toBeTruthy();
  expect(view.getByText("3 B–6 B / 12 B")).toBeTruthy();
  view.unmount();
});

it("Execute 聚合连续 read.query 子调用并展示查询行号与范围", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const q1 = tool("read", {
    id: "q1",
    toolCallId: "ex:1",
    arguments: JSON.stringify({
      path: "/tmp/post-session.jsonl",
      query: { format: "jsonl", count: true },
    }),
    result: '[{"count":305}]',
  });
  const q2 = tool("read", {
    id: "q2",
    toolCallId: "ex:2",
    arguments: JSON.stringify({
      path: "/tmp/post-session.jsonl",
      query: { format: "jsonl", from_line: 290, to_line: 305, fields: [{ path: "/type" }] },
    }),
    result: '[["message"]]',
  });
  const q3 = tool("read", {
    id: "q3",
    toolCallId: "ex:3",
    arguments: JSON.stringify({
      path: "/tmp/post-session.jsonl",
      query: {
        format: "jsonl",
        line: 292,
        select: "/message/content",
        fields: [{ path: "/ToolCall/name" }],
      },
    }),
    result: '[["write"]]',
  });
  const err = tool("read", {
    id: "q4",
    toolCallId: "ex:4",
    status: "error",
    isError: true,
    arguments: JSON.stringify({
      path: "/tmp/post-session.jsonl",
      query: { format: "jsonl", from_line: -20, fields: [{ path: "/type" }] },
    }),
    result: "[E_OUTPUT_LIMIT] Query result too large.",
  });
  const view = render(
    <ActivityGroup
      blocks={[
        tool("execute", {
          id: "ex",
          toolCallId: "ex",
          arguments: '{"description":"核验新增记录"}',
          children: [q1, q2, q3, err],
        }),
      ]}
      live={false}
      sessionId="child-query-group"
    />,
  );
  // 连续成功的 3 次同文件 query 聚合成单行；失败调用独立保留（共 2 个 Read post-session.jsonl 行）
  const readBtns = view.getAllByRole("button", { name: "Read post-session.jsonl" });
  expect(readBtns).toHaveLength(2);
  expect(view.getByText("3 queries")).toBeTruthy();
  expect(view.getByText("last 20 · query")).toBeTruthy();
  // 点开聚合行后每条子查询清晰区分 count / 区间 / select
  fireEvent.click(readBtns[0]);
  expect(view.getByText("count")).toBeTruthy();
  expect(view.getByText("post-session.jsonl:290-305")).toBeTruthy();
  expect(view.getByText("post-session.jsonl:292")).toBeTruthy();
  expect(view.getByText("/message/content")).toBeTruthy();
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

it("简略档的流式思考手动收起后隐藏正文，继续输出时也保持收起", async () => {
  usePrefs.setState({ thinkingDetail: "brief" });
  const block = {
    kind: "reasoning",
    id: "live",
    text: "**实时思考正文**",
    startedAt: Date.now(),
  } as const;
  const view = render(<ActivityGroup blocks={[block]} live sessionId="s" />);
  const toggle = view.getByRole("button", { name: "Thinking" });
  expect(view.getByText("实时思考正文")).toBeTruthy();

  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  await waitFor(() => expect(view.queryByText("实时思考正文")).toBeNull());

  view.rerender(
    <ActivityGroup blocks={[{ ...block, text: "**后续思考正文**" }]} live sessionId="s" />,
  );
  expect(view.queryByText("后续思考正文")).toBeNull();
  // 流式手动收起后若思考结束，折叠态恢复单行摘要预览。
  view.rerender(
    <ActivityGroup
      blocks={[{ ...block, text: "**后续思考正文**", durationMs: 1200 }]}
      live={false}
      sessionId="s"
    />,
  );
  expect(view.getByRole("button", { name: "Thought for 1.2s 后续思考正文" })).toBeTruthy();
  fireEvent.click(toggle);
  expect(view.getByText("后续思考正文", { selector: '[data-streamdown="strong"]' })).toBeTruthy();
});

it("进行中的轮次里，缺少耗时的历史思考只显示已完成标题和简略摘要，展开再折叠保留预览", async () => {
  usePrefs.setState({ thinkingDetail: "brief" });
  const block = { kind: "reasoning", id: "history", text: "**历史思考正文**" } as const;
  const view = render(<ActivityGroup blocks={[block]} live sessionId="s" />);
  const toggle = view.getByRole("button", { name: "Thought 历史思考正文" });
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  const prose = { selector: '[data-streamdown="strong"]' };
  expect(view.queryByText("历史思考正文", prose)).toBeNull();
  fireEvent.click(toggle);
  expect(view.getByText("历史思考正文", prose)).toBeTruthy();
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  await waitFor(() => expect(view.queryByText("历史思考正文", prose)).toBeNull());
  expect(view.getByRole("button", { name: "Thought 历史思考正文" })).toBeTruthy();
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

it("bash 中段归档警告在隐藏和简略档收至右侧徽标，不混入正文或下方刷屏", async () => {
  const notice = "[… 4096 bytes omitted; full output: artifact://build]";
  for (const level of ["hidden", "brief"] as const) {
    usePrefs.setState({ toolDetail: level });
    const result = `开始\n${notice}\n${Array.from({ length: 10 }, (_, index) => `日志${index}`).join("\n")}`;
    const view = render(
      <ActivityGroup blocks={[tool("bash", { result })]} live={false} sessionId="warnings" />,
    );
    expect(view.queryByText(notice)).toBeNull();
    const badge = view.container.querySelector<HTMLElement>('[data-hint-badge="warn"]');
    expect(badge).not.toBeNull();
    expect(badge?.getAttribute("aria-label")).toContain("4.0 KB");
    if (badge) fireEvent.click(badge);
    await waitFor(() => {
      const content = document.body.querySelector('[data-slot="hover-card-content"]');
      expect(content?.textContent).toContain("Output truncated (~4.0 KB omitted");
    });
    view.unmount();
  }
});

it("常规分页不挂警告徽标，截断与锚点撤销在右侧展示圆角警告徽标并给出可读摘要", async () => {
  usePrefs.setState({ toolDetail: "brief" });
  const paging = "[Showing lines 1-300 of 869. Use offset=301 to continue.]";
  const budgetCut =
    "[Showing lines 1-120 of 869; byte budget truncated the 300-line page. Use offset=121 to continue.]";
  const revoked =
    "[Output truncated; edit anchors from reads/greps in this execute call were revoked. Re-read files directly before editing.]";
  const grepLimit =
    '[Match budget reached in crates/moc-core/src/config/schema/tools.rs; continue with {"path":"crates/moc-core/src/config/schema/tools.rs","offset":356,"skip":0}, keeping the same pattern and options]';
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
        tool("grep", {
          id: "g-limit",
          arguments:
            '{"path":"crates/moc-core/src/config/schema/tools.rs","pattern":"BrowserToolConfig","limit":2}',
          result: `tools.rs:21:x\n${grepLimit}`,
        }),
      ]}
      live={false}
      sessionId="notice-tones"
    />,
  );
  // 任何原始模型指令均不应直接出现在工具流正文下方
  expect(view.queryByText(paging)).toBeNull();
  expect(view.queryByText(budgetCut)).toBeNull();
  expect(view.queryByText(revoked)).toBeNull();
  expect(view.queryByText(grepLimit)).toBeNull();
  // 常规分页仅在标题行尾注展示 of 869，不挂 Warn 徽标；后三项挂右侧 Warn 徽标
  expect(view.getAllByText("of 869")).toHaveLength(2);
  const badges = view.container.querySelectorAll<HTMLElement>('[data-hint-badge="warn"]');
  expect(badges).toHaveLength(3);
  expect(badges[0]?.getAttribute("aria-label")).toContain("1–120");
  expect(badges[1]?.getAttribute("aria-label")).toContain(
    "edit anchors from this call were revoked",
  );
  expect(badges[2]?.getAttribute("aria-label")).toContain("limit (2)");
  expect(badges[2]?.getAttribute("aria-label")).not.toContain('"offset"');
  // 悬停/点击 grep 警告图标展示人类可读摘要与受影响文件名
  fireEvent.click(badges[2]);
  await waitFor(() => {
    const content = document.body.querySelector('[data-slot="hover-card-content"]');
    expect(content?.textContent).toContain("Match limit (2) reached; more matches omitted");
    expect(content?.textContent).toContain("tools.rs");
  });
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
  expect(view.queryByText("Read (2)")).toBeNull();
  expect(view.getByRole("button", { name: "Read 2 files" })).toBeTruthy();
  expect(view.getByText("2 files")).toBeTruthy();
  expect(view.getByText("!! Bash · excluded from context")).toBeTruthy();
  expect(view.getByText("IRC")).toBeTruthy();
  expect(view.getByText("◀ Scout")).toBeTruthy();
  expect(view.getByText("injected")).toBeTruthy();
  // [E_PREFER_BUILTIN] 标题使用警告色而非 destructive 红，并展示写/改拦截提示与 Tooltip 降级文案
  const pbButton = view.getByRole("button", { name: /Bash cat a\.rs/ });
  expect(pbButton.parentElement?.innerHTML).toContain("text-warn");
  expect(pbButton.parentElement?.innerHTML).not.toContain("text-destructive");
  const hint = pbButton.parentElement?.querySelector<HTMLElement>("[data-forward-hint]");
  expect(hint?.textContent).toBe("Read");
  expect(hint?.getAttribute("data-forward-mode")).toBe("blocked");
  expect(hint?.getAttribute("title")).toBe("Not run; prompted to use built-in Read");
  view.unmount();

  // 挂载 TooltipProvider 时悬停导流提示展示简短 Radix Tooltip，区分透明转发与写改拦截
  const withTooltip = render(
    <TooltipProvider delayDuration={0}>
      <ActivityGroup
        blocks={[
          tool("bash", {
            id: "pb-tip",
            status: "error",
            isError: true,
            arguments: '{"command":"sed -i s/a/b/ a.rs"}',
            result: '[E_PREFER_BUILTIN] Command was NOT executed.\n- edit {"path":"a.rs"}',
          }),
          tool("bash", {
            id: "pb-exec",
            status: "completed",
            isError: false,
            arguments: '{"description":"Search foo","command":"rg foo src"}',
            result: "[src/a.rs#1234]:1:foo\n[Forwarded to grep; call grep directly next time]",
          }),
        ]}
        live={false}
        sessionId="pb-tip"
      />
    </TooltipProvider>,
  );
  const triggers = withTooltip.container.querySelectorAll<HTMLElement>("[data-forward-hint]");
  expect(triggers).toHaveLength(2);
  expect(triggers[0].getAttribute("data-forward-mode")).toBe("blocked");
  expect(triggers[0].getAttribute("title")).toBeNull();
  expect(triggers[1].getAttribute("data-forward-mode")).toBe("executed");
  expect(triggers[1].textContent).toBe("Grep");
  expect(withTooltip.container.textContent).not.toContain("Command was NOT executed");
  expect(withTooltip.container.textContent).not.toContain("[Forwarded to grep");
  fireEvent.pointerMove(triggers[1]);
  await waitFor(() => {
    expect(document.body.querySelector('[data-slot="tooltip-content"]')?.textContent).toBe(
      "Ran via built-in Grep",
    );
  });
  withTooltip.unmount();
});

it("skill 工具行优先保留 name 不被长描述挤占，次级描述单独收缩截断", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const description =
    "Manages shadcn components and projects — adding, searching, fixing, debugging, styling, and composing UI.";
  const view = render(
    <ActivityGroup
      blocks={[
        tool("skill", {
          id: "sk-1",
          arguments: '{"name":"shadcn"}',
          result: `Skill description: ${description}\nbody`,
          durationMs: 0,
        }),
      ]}
      live={false}
      sessionId="skill-priority"
    />,
  );
  const nameEl = view.getByText("shadcn");
  const descEl = view.getByText(description);
  expect(nameEl.className).toContain("shrink-0");
  expect(nameEl.className).toContain("max-w-full");
  expect(nameEl.className).toContain("truncate");
  expect(descEl.className).toContain("min-w-0");
  expect(descEl.className).toContain("truncate");
  expect(descEl.className).not.toContain("shrink-0");
  expect(nameEl.parentElement?.className).toContain("overflow-hidden");
  view.unmount();
});

it("前后台与历史回放 bash 语义一致：非零退出和信号终止仅尾注警示且可展开，停止中性，超时与常驻退出标红", () => {
  usePrefs.setState({ toolDetail: "hidden" });
  const view = render(
    <ActivityGroup
      blocks={[
        tool("bash", {
          id: "exit-nonzero",
          status: "error",
          isError: true,
          arguments: '{"description":"Run rg check","command":"rg missing"}',
          result: "no matches\n(exit 1)",
        }),
        tool("bash", {
          id: "sig-term",
          status: "error",
          isError: true,
          arguments: '{"description":"Signal job","command":"sleep 10"}',
          result: "interrupted\n(terminated by signal SIGTERM)",
        }),
        tool("bash", {
          id: "timed-out",
          status: "error",
          isError: true,
          arguments: '{"description":"Slow command","command":"sleep 99"}',
          result: "partial\n(killed after 30s timeout)",
        }),
        {
          kind: "bash",
          id: "manual-cancelled",
          command: "sleep 30",
          output: "\n[Command cancelled]",
          status: "cancelled",
          isError: false,
          atMs: 1,
        },
        tool("bash", {
          id: "persistent-exit0",
          status: "error",
          isError: true,
          arguments: '{"description":"Dev server","command":"pnpm dev"}',
          job: {
            job_id: "job_p",
            tool_call_id: "persistent-exit0",
            command: "pnpm dev",
            description: "Dev server",
            status: "exited",
            exit_code: 0,
            lifecycle: "persistent",
            origin: "explicit",
            stalled: false,
            output_elided: false,
            started_at_ms: 1,
            duration_ms: 1200,
            log_uri: "artifact://jobs/job_p.log",
          },
        }),
      ]}
      live={false}
      sessionId="bash-semantics"
    />,
  );

  // 普通非零退出：动词不染红、无红叉，仅尾注 exit 1 为 text-warn，且点击可展开查看输出
  const nonZeroRow = view.getByRole("button", { name: /Bash Run rg check/ }).parentElement;
  expect(nonZeroRow?.innerHTML).not.toContain("text-destructive");
  expect(view.getByText("exit 1").className).toContain("text-warn");
  fireEvent.click(view.getByRole("button", { name: /Bash Run rg check/ }));
  expect(view.getByText(/no matches/)).toBeTruthy();

  // 信号终止：非失败，尾注 SIGTERM 为 text-warn
  const sigRow = view.getByRole("button", { name: /Bash Signal job/ }).parentElement;
  expect(sigRow?.innerHTML).not.toContain("text-destructive");
  expect(view.getByText("SIGTERM").className).toContain("text-warn");

  // 超时：明确失败，标 text-destructive
  const timeoutRow = view.getByRole("button", { name: /Bash Slow command/ }).parentElement;
  expect(timeoutRow?.innerHTML).toContain("text-destructive");
  expect(view.getByText("timeout").className).toContain("text-destructive");

  // 手动命令取消：中性 Cancelled，无红叉
  const cancelledRow = view.getByRole("button", { name: /! Bash sleep 30/ }).parentElement;
  expect(cancelledRow?.innerHTML).not.toContain("text-destructive");
  expect(view.getByText("Cancelled").className).toContain("text-text-tertiary");

  // persistent 服务意外退出（即使 exit 0）：明确失败，标 text-destructive
  const persistentRow = view.getByRole("button", { name: /Bash Dev server/ }).parentElement;
  expect(persistentRow?.innerHTML).toContain("text-destructive");
  expect(view.getByText("exited unexpectedly · exit 0").className).toContain("text-destructive");
  view.unmount();
});

it("批量合并组与 execute 嵌套子工具均使用树形分支连接线，且外层显示精简摘要", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const view = render(
    <ActivityGroup
      blocks={[
        tool("read", {
          id: "r1",
          toolCallId: "r1",
          batchId: "b1",
          arguments: '{"path":"src/a.ts","offset":1,"limit":10}',
          result: "[src/a.ts#1111]\n1│a\n[Showing lines 1-10 of 40. Use offset=11 to continue.]",
        }),
        tool("read", {
          id: "r2",
          toolCallId: "r2",
          batchId: "b1",
          arguments: '{"path":"src/a.ts","offset":11,"limit":12}',
          result: "[src/a.ts#1111]\n11│b\n[Showing lines 11-22 of 40. Use offset=23 to continue.]",
        }),
        tool("execute", {
          id: "ex1",
          toolCallId: "ex1",
          arguments: '{"description":"batch inspect"}',
          result: "ok",
          children: [
            tool("read", {
              id: "c1",
              toolCallId: "c1",
              arguments: '{"path":"Cargo.toml"}',
              result: "[Cargo.toml#1111]\n1│[package]",
            }),
            tool("grep", {
              id: "c2",
              toolCallId: "c2",
              arguments: '{"pattern":"tokio"}',
              result: "Cargo.toml:2:tokio",
            }),
          ],
        }),
      ]}
      live={false}
      sessionId="tree-branches"
    />,
  );

  // 同文件两段读取去重为 1 file · 22 lines，不显示 Read (2)
  expect(view.queryByText("Read (2)")).toBeNull();
  const groupToggle = view.getByRole("button", { name: "Read 1 file · 22 lines" });
  expect(groupToggle).toBeTruthy();

  // execute 嵌套子工具在默认折叠组未展开时已有自己的树形分支连接线
  const nestedBranches = view.container.querySelectorAll<HTMLElement>("[data-tree-branch]");
  expect(Array.from(nestedBranches).map((el) => el.getAttribute("data-tree-branch"))).toEqual([
    "middle",
    "last",
  ]);

  // 展开 Read 合并组后，组内子项也渲染树形分支连接线
  fireEvent.click(groupToggle);
  const allBranches = view.container.querySelectorAll<HTMLElement>("[data-tree-branch]");
  expect(Array.from(allBranches).map((el) => el.getAttribute("data-tree-branch"))).toEqual([
    "middle",
    "last",
    "middle",
    "last",
  ]);
  view.unmount();
});

it("会话可视化工件在活动流展示自然语言标题且不展开 HTML diff 或计入改动行数，点击直接打开侧栏预览", () => {
  usePrefs.setState({ toolDetail: "brief" });
  const initialFiles = useFiles.getState();
  const initialPanel = usePanel.getState();
  const rpcSpy = vi.spyOn(rpc, "call").mockResolvedValue({
    content: "<title>Context Popover Mockup</title>",
    encoding: "utf8",
    size: 36,
    truncated: false,
  });
  const widgetTool = tool("write", {
    id: "w-art",
    toolCallId: "w-art",
    arguments: JSON.stringify({
      path: "artifact://widgets/context-popover-mockup.html",
      content: "<!doctype html><title>Context Popover Mockup</title><div>hello</div>",
    }),
    result: "wrote 1 line",
    diff: {
      files: [
        {
          path: "artifact://widgets/context-popover-mockup.html",
          hunks: [
            {
              old_start: 0,
              new_start: 1,
              lines: [
                {
                  kind: "insert",
                  old_no: null,
                  new_no: 1,
                  text: "<!doctype html><title>Context Popover Mockup</title><div>hello</div>",
                },
              ],
            },
          ],
        },
      ],
      truncated: false,
    },
  });
  const sketchTool = tool("write", {
    id: "s-art",
    toolCallId: "s-art",
    arguments: JSON.stringify({
      path: "artifact://sketches/auth-flow-v1.json",
      content: '{"title":"Auth Flow","layout":"LR","nodes":[]}',
    }),
    result: "wrote 1 line",
  });
  const view = render(
    <TooltipProvider>
      <ActivityGroup blocks={[widgetTool, sketchTool]} live={false} sessionId="artifact-row" />
    </TooltipProvider>,
  );
  try {
    expect(view.getByText("Context Popover Mockup")).toBeTruthy();
    expect(view.getByText("Auth Flow")).toBeTruthy();
    expect(view.container.textContent).not.toContain("context-popover-mockup.html");
    expect(view.container.textContent).not.toContain("auth-flow-v1.json");
    expect(view.container.textContent).not.toContain("<!doctype html>");
    expect(turnDiffTotal([widgetTool, sketchTool])).toEqual({ added: 0, removed: 0 });

    // 点击整行直接打开侧栏预览并固定标签
    fireEvent.click(view.getByRole("button", { name: "Created Context Popover Mockup" }));
    const panel = selectSessionPanel(usePanel.getState(), "artifact-row");
    expect(
      panel.groups.primary.tabs.some(
        (tab) => tab.key === "file:res:artifact://widgets/context-popover-mockup.html",
      ),
    ).toBe(true);
  } finally {
    view.unmount();
    rpcSpy.mockRestore();
    useFiles.setState(initialFiles);
    usePanel.setState(initialPanel);
  }
});

it("swarm-wake 渲染为紧凑活动行，点击 #seq 打开蜂群看板并定位到对应帖", () => {
  const initialPanel = usePanel.getState();
  const view = render(
    <TooltipProvider>
      <ActivityGroup
        blocks={[
          {
            kind: "swarm-wake",
            id: "sw-1",
            entryId: "e-sw-1",
            swarmId: "sw_demo",
            wakeKind: "board",
            head: 103,
            body: "Board update through #103. Read relevant posts with read_board before responding.",
            atMs: 1000,
          },
        ]}
        live={false}
        sessionId="swarm-row-session"
      />
    </TooltipProvider>,
  );
  try {
    expect(view.getByText("Board update")).toBeTruthy();
    expect(view.getByText("swarm")).toBeTruthy();
    // board 唤醒默认折叠原文，保持活动流简洁
    expect(view.queryByText(/Read relevant posts/)).toBeNull();

    // 点击 #103 打开蜂群面板并登记跳帖焦点
    fireEvent.click(view.getByRole("button", { name: "#103" }));
    const state = usePanel.getState();
    const panel = selectSessionPanel(state, "swarm-row-session");
    expect(panel.groups.primary.tabs.some((tab) => tab.key === "swarm")).toBe(true);
    expect(state.swarmFocus["swarm-row-session"]).toMatchObject({
      swarmId: "sw_demo",
      seq: 103,
    });
  } finally {
    view.unmount();
    usePanel.setState(initialPanel);
  }
});

it("tailThinkingMarkdown 短文本原样返回，长思考裁剪至有界尾部并保持围栏代码块闭合语义", () => {
  const short = "简短分析步骤";
  expect(tailThinkingMarkdown(short)).toBe(short);

  const paragraphs = Array.from({ length: 40 }, (_, i) => `第 ${i} 段分析：${"数据".repeat(30)}`);
  const longPlain = paragraphs.join("\n\n");
  const clipped = tailThinkingMarkdown(longPlain);
  expect(clipped.length).toBeLessThan(longPlain.length);
  expect(clipped.length).toBeLessThanOrEqual(1200);
  expect(clipped).toContain("第 39 段分析");

  // 裁剪点落在未闭合代码块内时，补齐开启围栏防止尾部代码被误解析为普通段落。
  const fenced = `${"前情提要\n".repeat(120)}\`\`\`ts\n${"const x = 1;\n".repeat(90)}const tail = 42;`;
  const clippedFenced = tailThinkingMarkdown(fenced);
  expect(clippedFenced.startsWith("```ts\n")).toBe(true);
  expect(clippedFenced).toContain("const tail = 42;");
});
