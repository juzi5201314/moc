import { describe, expect, it } from "vitest";
import {
  extractReasoningHeading,
  extractReasoningTail,
  formatToolFocus,
  resolveLiveFocus,
} from "@/lib/live-focus";
import type { Block, ToolBlock } from "@/lib/transcript-model";

function tool(name: string, extra: Partial<ToolBlock> = {}): ToolBlock {
  return {
    kind: "tool",
    id: `t-${name}`,
    toolCallId: `c-${name}`,
    name,
    arguments: "{}",
    status: "running",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...extra,
  };
}

describe("extractReasoningHeading", () => {
  it("提取最后一个已闭合粗体或 ATX 标题，并忽略代码块和未闭合半截标题", () => {
    expect(extractReasoningHeading("**Preparing prefix tests**\nChecking tables")).toEqual({
      heading: "Preparing prefix tests",
      pendingHeading: false,
    });
    expect(
      extractReasoningHeading(
        "**Preparing prefix tests**\nBody\n\n```md\n**Not a heading**\n```\n\n**Refining cache",
      ),
    ).toEqual({
      heading: "Preparing prefix tests",
      pendingHeading: true,
    });
    expect(extractReasoningHeading("**Preparing")).toEqual({
      heading: undefined,
      pendingHeading: true,
    });
    expect(extractReasoningHeading("## Inspecting spans")).toEqual({
      heading: undefined,
      pendingHeading: true,
    });
    expect(extractReasoningHeading("## Inspecting spans\nnext line")).toEqual({
      heading: "Inspecting spans",
      pendingHeading: false,
    });
  });
});

describe("extractReasoningTail", () => {
  it("清理 Markdown 标记并保留尾部自然语言内容", () => {
    expect(extractReasoningTail("- 检查 `prefix.rs` 的**索引**\n- 对比缓存键")).toBe(
      "检查 prefix.rs 的索引 对比缓存键",
    );
    const long = `${"alpha ".repeat(80)}tail phrase here`;
    const tail = extractReasoningTail(long);
    expect(tail.endsWith("tail phrase here")).toBe(true);
    expect(tail.length).toBeLessThanOrEqual(320);
  });
});

describe("formatToolFocus", () => {
  it("按工具语义格式化常用文件/搜索/命令工具并自动裁剪路径为文件名", () => {
    expect(
      formatToolFocus(
        tool("bash", {
          arguments: JSON.stringify({
            description: "Run prefix crate checks",
            command: "cargo check -p gugu-sema",
          }),
        }),
      ),
    ).toBe("Run prefix crate checks");
    expect(
      formatToolFocus(
        tool("bash", {
          arguments: JSON.stringify({
            description: "Run prefix crate checks",
          }),
        }),
        "done",
      ),
    ).toBe("Ran prefix crate checks");
    expect(
      formatToolFocus(
        tool("bash", {
          arguments: JSON.stringify({ command: "cargo fmt --all && cargo check -p gugu-sema" }),
        }),
      ),
    ).toBe("Running cargo fmt --all && cargo check -p gugu-sema");
    expect(
      formatToolFocus(
        tool("bash", {
          status: "generating",
          arguments: "",
          preview: {
            target: "",
            summary: "",
            body: "cargo test -p moc-core\necho done",
            language: "bash",
            truncated: false,
          },
        }),
      ),
    ).toBe("Running cargo test -p moc-core");
    expect(
      formatToolFocus(tool("read", { arguments: JSON.stringify({ path: "crates/a/prefix.rs" }) })),
    ).toBe("Reading prefix.rs");
    expect(
      formatToolFocus(
        tool("read", { arguments: JSON.stringify({ path: "crates/a/prefix.rs" }) }),
        "done",
      ),
    ).toBe("Read prefix.rs");
    expect(
      formatToolFocus(
        tool("grep", {
          arguments: JSON.stringify({ pattern: "BuiltinPrefix", path: "crates/gugu-gir" }),
        }),
      ),
    ).toBe("Searching BuiltinPrefix in gugu-gir");
    expect(
      formatToolFocus(
        tool("grep", {
          arguments: JSON.stringify({ pattern: "BuiltinPrefix", path: "." }),
        }),
      ),
    ).toBe("Searching BuiltinPrefix");
    expect(
      formatToolFocus(
        tool("grep", {
          status: "generating",
          arguments: "",
          preview: {
            target: "crates/moc-core/src",
            summary: "",
            body: "",
            language: null,
            truncated: false,
          },
        }),
      ),
    ).toBe("Searching in src");
    expect(
      formatToolFocus(tool("edit", { arguments: JSON.stringify({ path: "src/lib.rs" }) })),
    ).toBe("Editing lib.rs");
    expect(
      formatToolFocus(
        tool("write", { arguments: JSON.stringify({ path: "crates/a/new.ts" }) }),
        "done",
      ),
    ).toBe("Wrote new.ts");
    expect(
      formatToolFocus(
        tool("web_fetch", {
          arguments: JSON.stringify({
            urls: [
              "https://docs.rs/tokio/latest/tokio/sync/struct.Mutex.html",
              "https://example.com/b",
            ],
          }),
        }),
      ),
    ).toBe("Fetching docs.rs/…/struct.Mutex.html +1");
  });

  it("覆盖全部扩展内置工具（job/browser/image_gen/swarm/goal/agent/todo/report）与 MCP 路径缩略", () => {
    expect(
      formatToolFocus(tool("job", { arguments: JSON.stringify({ op: "wait", job_id: "job_1" }) })),
    ).toBe("Waiting for job_1");
    expect(
      formatToolFocus(
        tool("job", {
          status: "generating",
          arguments: "",
          preview: {
            target: "output job_2",
            summary: "",
            body: "",
            language: null,
            truncated: false,
          },
        }),
      ),
    ).toBe("Checking job_2");
    expect(
      formatToolFocus(tool("job", { arguments: JSON.stringify({ op: "list" }) }), "done"),
    ).toBe("Listed jobs");

    // browser_run 无 description 时绝不吐 JS 源码
    expect(
      formatToolFocus(
        tool("browser_run", {
          arguments: JSON.stringify({ code: "await page.goto('https://example.com');" }),
        }),
      ),
    ).toBe("Running browser");
    expect(
      formatToolFocus(
        tool("browser_run", {
          arguments: JSON.stringify({
            description: "Check login form",
            code: "await page.click()",
          }),
        }),
      ),
    ).toBe("Check login form");
    expect(
      formatToolFocus(
        tool("browser_snapshot", { arguments: JSON.stringify({ selector: "main" }) }),
      ),
    ).toBe("Snapshotting main");
    expect(formatToolFocus(tool("browser_screenshot"))).toBe("Capturing screenshot");
    expect(
      formatToolFocus(
        tool("browser_pause_for_user", { arguments: JSON.stringify({ reason: "Complete 2FA" }) }),
      ),
    ).toBe("Waiting for browser: Complete 2FA");
    expect(formatToolFocus(tool("browser_close"), "done")).toBe("Closed browser");

    expect(
      formatToolFocus(
        tool("image_gen", {
          arguments: JSON.stringify({ prompt: "logo", output_path: "assets/icons/hero.png" }),
        }),
      ),
    ).toBe("Generating hero.png");
    expect(
      formatToolFocus(
        tool("image_gen", {
          arguments: JSON.stringify({ prompt: "brighten sky", reference_images: ["#1"] }),
        }),
        "done",
      ),
    ).toBe("Edited brighten sky");

    expect(
      formatToolFocus(
        tool("swarm", { arguments: JSON.stringify({ action: "add", name: "verifier" }) }),
      ),
    ).toBe("Adding verifier");
    expect(
      formatToolFocus(
        tool("post_message", { arguments: JSON.stringify({ channel: "design", text: "ok" }) }),
      ),
    ).toBe("Posting to #design");
    expect(formatToolFocus(tool("read_board"))).toBe("Reading board");
    expect(formatToolFocus(tool("swarm_wait"))).toBe("Waiting for swarm");

    expect(formatToolFocus(tool("get_goal"))).toBe("Reading goal");
    expect(
      formatToolFocus(
        tool("create_goal", { arguments: JSON.stringify({ objective: "Ship v2 release" }) }),
      ),
    ).toBe("Creating goal: Ship v2 release");
    expect(
      formatToolFocus(
        tool("update_goal", { arguments: JSON.stringify({ action: "complete" }) }),
        "done",
      ),
    ).toBe("Completed goal");

    expect(formatToolFocus(tool("list_agents"))).toBe("Listing agents");
    expect(
      formatToolFocus(tool("retry_agent", { arguments: JSON.stringify({ agent_id: "ag-1" }) })),
    ).toBe("Retrying ag-1");
    expect(
      formatToolFocus(
        tool("report", { arguments: JSON.stringify({ tool: "edit", summary: "bad anchor" }) }),
      ),
    ).toBe("Reporting edit");
    expect(
      formatToolFocus(
        tool("todo", { arguments: JSON.stringify({ op: "done", task: "Add tests" }) }),
      ),
    ).toBe("Completing Add tests");
    expect(
      formatToolFocus(
        tool("ask", {
          arguments: JSON.stringify({
            questions: [{ id: "q1", header: "Style", question: "Pick a style?" }],
          }),
        }),
      ),
    ).toBe("Asking: Style");
    expect(formatToolFocus(tool("exit_plan"))).toBe("Submitting plan");
    expect(
      formatToolFocus(tool("clm_context", { arguments: JSON.stringify({ op: "read" }) })),
    ).toBe("Reading context");

    // wait_agent 优先展示活跃子代理的实时进度，并自动把路径缩为文件名
    expect(
      formatToolFocus(
        tool("wait_agent", {
          progress: [
            {
              agent_id: "a1",
              title: "Explorer",
              status: "running",
              elapsed_ms: 1200,
              activity: "read crates/moc-core/src/lib.rs",
            },
            {
              agent_id: "a2",
              title: "Verifier",
              status: "running",
              elapsed_ms: 800,
            },
          ],
        }),
      ),
    ).toBe("Explorer · Reading lib.rs +1");

    // MCP/插件工具路径参数仅保留文件名
    expect(
      formatToolFocus(
        tool("mcp__fs__read_file", {
          arguments: JSON.stringify({ file_path: "/home/soeur/project/moc/Cargo.toml" }),
        }),
      ),
    ).toBe("Reading Cargo.toml");
    expect(
      formatToolFocus(
        tool("mcp__github__get_issue", {
          arguments: JSON.stringify({ url: "https://github.com/org/repo/issues/42" }),
        }),
      ),
    ).toBe("Calling mcp__github__get_issue: github.com/…/42");
  });
});

describe("resolveLiveFocus", () => {
  it("支持嵌套子调用、上下文压缩、权限审批、sidekick 透传与工具完成态保留", () => {
    const parent = tool("execute", {
      id: "exec-1",
      arguments: JSON.stringify({ description: "Inspect modules" }),
      children: [
        tool("read", {
          id: "child-1",
          arguments: JSON.stringify({ path: "crates/gugu-gir/src/prefix.rs" }),
        }),
      ],
    });
    expect(resolveLiveFocus([parent])).toMatchObject({
      text: "Reading prefix.rs",
      mode: "discrete",
    });

    // 无描述的 execute 完成后，回退展示最后完成的子调用精简完成态
    const completedParent = tool("execute", {
      id: "exec-2",
      status: "completed",
      arguments: "{}",
      children: [
        tool("read", {
          id: "child-2",
          status: "completed",
          arguments: JSON.stringify({ path: "crates/a/foo.rs" }),
          result: "ok",
        }),
      ],
    });
    expect(resolveLiveFocus([completedParent])).toMatchObject({
      text: "Read foo.rs",
      mode: "discrete",
    });

    // 上下文压缩进行中与刚完成态
    expect(
      resolveLiveFocus([
        {
          kind: "status",
          id: "cmp-1",
          tone: "info",
          text: "Compacting context...",
          compaction: { phase: "running" },
        },
      ]),
    ).toMatchObject({ text: "Compacting context", mode: "discrete" });
    expect(
      resolveLiveFocus([
        {
          kind: "status",
          id: "cmp-1",
          tone: "info",
          text: "Compacted",
          compaction: { phase: "done" },
        },
      ]),
    ).toMatchObject({ text: "Compacted context", mode: "discrete" });

    // 等待审批态优先高亮 warn
    expect(
      resolveLiveFocus([
        tool("bash", {
          awaitingPermission: true,
          arguments: JSON.stringify({ command: "rm -rf target" }),
        }),
      ]),
    ).toMatchObject({
      text: "Waiting for approval · Running rm -rf target",
      tone: "warn",
    });

    // sidekick 不抢占后续正在流式的思考标题，单独存在时统一回退 fallback Working
    expect(
      resolveLiveFocus([
        tool("sidekick", { arguments: '{"message":"内部交接"}' }),
        { kind: "reasoning", id: "r-side", text: "**Analyzing patch**\nbody", startedAt: 0 },
      ]),
    ).toMatchObject({ text: "Analyzing patch", mode: "discrete" });
    expect(
      resolveLiveFocus([tool("sidekick", { arguments: '{"message":"内部交接"}' })]),
    ).toMatchObject({ text: "Working", fallback: true });
  });

  it("在思考小标题、连续思考滚动、刚完成工具与默认 Working 之间正确切换", () => {
    const blocks: Block[] = [
      { kind: "reasoning", id: "r1", text: "**Preparing prefix tests**\nChecking", startedAt: 0 },
    ];
    expect(resolveLiveFocus(blocks)).toMatchObject({
      text: "Preparing prefix tests",
      mode: "discrete",
    });

    const plain1 = resolveLiveFocus([
      { kind: "reasoning", id: "r2", text: "Let me inspect the prefix table first", startedAt: 0 },
    ]);
    const plain2 = resolveLiveFocus([
      {
        kind: "reasoning",
        id: "r2",
        text: "Let me inspect the prefix table first and check span bindings",
        startedAt: 0,
      },
    ]);
    expect(plain1).toMatchObject({ mode: "stream", key: "reasoning:r2" });
    expect(plain2).toMatchObject({
      mode: "stream",
      key: "reasoning:r2",
      text: "Let me inspect the prefix table first and check span bindings",
    });

    // 工具刚完成等待下一轮模型响应时，保留精简完成态而不掉回 Working
    expect(
      resolveLiveFocus([
        tool("read", {
          status: "completed",
          arguments: JSON.stringify({ path: "crates/a/main.rs" }),
          result: "ok",
        }),
      ]),
    ).toMatchObject({ text: "Read main.rs", mode: "discrete" });

    // 新思考首行标题未闭合的短瞬间，暂留前序已完成工具，无前序工具时回退 Working
    expect(
      resolveLiveFocus([
        tool("read", {
          status: "completed",
          arguments: JSON.stringify({ path: "src/app.tsx" }),
          result: "ok",
        }),
        { kind: "reasoning", id: "r-open", text: "**Prepa", startedAt: 0 },
      ]),
    ).toMatchObject({ text: "Read app.tsx", mode: "discrete" });
    expect(
      resolveLiveFocus([{ kind: "reasoning", id: "r3", text: "**Prepa", startedAt: 0 }]),
    ).toMatchObject({ text: "Working", fallback: true });

    // 已收尾的思考块之后不再穿越回更早的已完成工具
    expect(
      resolveLiveFocus([
        tool("read", {
          status: "completed",
          arguments: JSON.stringify({ path: "src/old.rs" }),
          result: "ok",
        }),
        { kind: "reasoning", id: "r4", text: "**历史思考**" },
      ]),
    ).toMatchObject({ text: "Working", fallback: true });

    expect(resolveLiveFocus([])).toMatchObject({ text: "Working", fallback: true });
    expect(resolveLiveFocus([], { replying: true }).key).toBe("replying");

    // 自动重试与供应商门禁等待态不得退化为普通 Working。
    expect(resolveLiveFocus([], { retryWait: { attempt: 2, maxAttempts: 10 } })).toMatchObject({
      text: "Retrying (2/10)",
      tone: "warn",
    });
    expect(
      resolveLiveFocus([], {
        providerWait: {
          provider: "cpa-cx",
          kind: "cooldown",
          wait_ms: 12000,
          message: "12.0s 后发送请求",
          at_ms: 100,
        },
      }),
    ).toMatchObject({ text: "Rate-limited", tone: "warn" });
    expect(
      resolveLiveFocus([], {
        providerWait: {
          provider: "cpa-cx",
          kind: "concurrency",
          in_flight: 1,
          limit: 1,
          message: "排队中",
          at_ms: 100,
        },
      }),
    ).toMatchObject({ text: "Queued (1/1)", tone: "warn" });
    expect(
      resolveLiveFocus([], {
        providerWait: {
          provider: "cpa-cx",
          kind: "probing",
          in_flight: 1,
          limit: 1,
          message: "探活中",
          at_ms: 100,
        },
      }),
    ).toMatchObject({ text: "Probing", tone: "warn" });
  });
});
