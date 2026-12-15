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

describe("formatToolFocus & resolveLiveFocus", () => {
  it("按工具语义格式化正在执行的工具（含 description 优先与嵌套子调用）", () => {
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
          arguments: JSON.stringify({ command: "cargo fmt --all && cargo check -p gugu-sema" }),
        }),
      ),
    ).toBe("Running cargo fmt --all && cargo check -p gugu-sema");
    expect(
      formatToolFocus(tool("read", { arguments: JSON.stringify({ path: "crates/a/prefix.rs" }) })),
    ).toBe("Reading prefix.rs");
    expect(
      formatToolFocus(
        tool("grep", {
          arguments: JSON.stringify({ pattern: "BuiltinPrefix", path: "crates/gugu-gir" }),
        }),
      ),
    ).toBe("Searching BuiltinPrefix in gugu-gir");
    expect(
      formatToolFocus(tool("edit", { arguments: JSON.stringify({ path: "src/lib.rs" }) })),
    ).toBe("Editing lib.rs");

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
  });

  it("在思考小标题、连续思考滚动与默认 Working 之间正确切换", () => {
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

    // 无来源、未闭合首行标题、或块均已收尾时回退到默认 Working。
    expect(resolveLiveFocus([])).toMatchObject({ text: "Working", fallback: true });
    expect(
      resolveLiveFocus([tool("sidekick", { arguments: '{"message":"内部交接"}' })]),
    ).toMatchObject({
      text: "Working",
    });
    expect(resolveLiveFocus([], { replying: true }).key).toBe("replying");
    expect(
      resolveLiveFocus([{ kind: "reasoning", id: "r3", text: "**Prepa", startedAt: 0 }]),
    ).toMatchObject({ text: "Working", fallback: true });
    expect(resolveLiveFocus([{ kind: "reasoning", id: "r4", text: "**历史思考**" }])).toMatchObject(
      { text: "Working", fallback: true },
    );
    expect(resolveLiveFocus([tool("read", { status: "completed", result: "ok" })])).toMatchObject({
      text: "Working",
      fallback: true,
    });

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
