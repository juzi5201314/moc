// @vitest-environment jsdom

import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SessionStatusPopover } from "@/components/chat/session-status-popover";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { ConfigGetResult, SessionUsageResult, SkillsListResult } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { openFile } from "@/store/files";
import { useMcp } from "@/store/mcp";
import { useUi } from "@/store/ui";

vi.mock("@/store/files", async (original) => ({
  ...(await original<typeof import("@/store/files")>()),
  openFile: vi.fn(),
}));

const summary = {
  model: "p/m",
  source: "session" as const,
  input_tokens: 1000,
  output_tokens: 100,
  cached_input_tokens: 0,
  calls: 1,
  active_ms: 2000,
  ttft_ms: 1000,
  ttft_calls: 1,
  gen_ms: 1000,
};
const usage: SessionUsageResult = { models: [summary], total: summary, tool_ms: 0 };
const skills: SkillsListResult = {
  skills: [
    {
      name: "rust",
      description: "Rust 开发规范",
      source: "project .moc/skills (/repo)",
      path: "/repo/.moc/skills/rust/SKILL.md",
      loaded: true,
      model_invocable: true,
    },
    {
      name: "design",
      description: "界面设计规范",
      source: "user .moc/skills",
      path: "/skills/design/SKILL.md",
      loaded: false,
      model_invocable: false,
    },
  ],
};

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useI18n.setState({ locale: "zh" });
  useUi.setState({ statusPopover: null });
  useConnection.setState({ config: { cwd: "/repo", models: [] } as unknown as ConfigGetResult });
  useMcp.setState({ byCwd: {}, reconnecting: {} });
  vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "session/usage") return usage as never;
    if (method === "skills/list") return skills as never;
    if (method === "mcp/list") return { cwd: "/repo", servers: [] } as never;
    if (method === "agent/list") return { agents: [], roles: [] } as never;
    throw new Error(`未模拟的方法：${method}`);
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

function mount(sessionId = "s") {
  render(
    <TooltipProvider>
      <button type="button">外部</button>
      <SessionStatusPopover sessionId={sessionId} cwd="/repo" />
    </TooltipProvider>,
  );
}
function openSession() {
  fireEvent.click(screen.getByRole("button", { name: "会话状态" }));
}
function pressEscape() {
  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
}

describe("会话状态单浮层（原地钻取）", () => {
  it("触发器直接显示 xx tps，原地钻取 Usage 并按 Esc 逐层返回", async () => {
    mount();
    const trigger = screen.getByRole("button", { name: "会话状态" });
    await waitFor(() => expect(trigger.textContent).toContain("100.0 tps"));
    expect(trigger.textContent).not.toContain("Session");
    expect(screen.queryByRole("dialog")).toBeNull();

    openSession();
    const main = await screen.findByRole("button", { name: "查看本 session 用量" });
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(main.textContent).toContain("0.0%");
    expect(main.textContent).toContain("100.0/s");
    expect(main.textContent).toContain("—");
    expect(main.textContent).not.toContain("$0");

    // 点击进入 Usage 二级视图：保持单浮层原地切换，不重复拉取 session/usage
    fireEvent.click(main);
    await waitFor(() =>
      expect(screen.getByRole("dialog", { name: "查看本 session 用量" })).toBeTruthy(),
    );
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    expect(
      vi.mocked(rpc.call).mock.calls.filter(([method]) => method === "session/usage"),
    ).toHaveLength(1);

    // Esc 退回总览，再按 Esc 关闭
    pressEscape();
    await waitFor(() =>
      expect(useUi.getState().statusPopover).toEqual({ sessionId: "s", kind: "session" }),
    );
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    pressEscape();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("原地切换 MCP / Skills、支持按来源搜索并点击打开文件", async () => {
    mount();
    openSession();
    const skillsRow = await screen.findByRole("button", { name: /Skills/ });
    await waitFor(() => expect(skillsRow.textContent).toContain("1 loaded"));
    fireEvent.click(skillsRow);

    const searchInput = await screen.findByPlaceholderText("Search skills…");
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    const panel = screen.getByRole("dialog", { name: "查看当前会话的技能" });
    expect(within(panel).getByText("Loaded")).toBeTruthy();
    expect(within(panel).getByText("Manual")).toBeTruthy();
    expect(within(panel).getByText("project · .moc")).toBeTruthy();

    fireEvent.change(searchInput, { target: { value: "project" } });
    expect(within(panel).queryByText("design")).toBeNull();

    // 返回总览后切到 MCP
    fireEvent.click(within(panel).getByRole("button", { name: "Back" }));
    fireEvent.click(await screen.findByRole("button", { name: /MCP/ }));
    await screen.findByText("当前 workspace 未配置任何 MCP 服务。");
    expect(screen.getAllByRole("dialog")).toHaveLength(1);

    // 回到 Skills 并点击整行打开 SKILL.md，同时关闭浮层
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    fireEvent.click(await screen.findByRole("button", { name: /Skills/ }));
    fireEvent.click(await screen.findByRole("button", { name: /rust/ }));
    expect(openFile).toHaveBeenCalledWith("s", { kind: "resource", uri: "skill://rust/SKILL.md" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("斜杠命令直达各子视图，草稿显示 — tps 且不创建会话", async () => {
    mount("draft-session");
    const trigger = screen.getByRole("button", { name: "会话状态" });
    expect(trigger.textContent).toContain("— tps");

    act(() =>
      useUi.getState().set({ statusPopover: { sessionId: "draft-session", kind: "skills" } }),
    );
    await screen.findByPlaceholderText("Search skills…");
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
    fireEvent.click(await screen.findByRole("button", { name: /design/ }));
    expect(openFile).toHaveBeenCalledWith("draft-session", {
      kind: "fs",
      path: "/skills/design/SKILL.md",
    });
    expect(rpc.call).toHaveBeenCalledWith("skills/list", { cwd: "/repo" });
    expect(
      vi
        .mocked(rpc.call)
        .mock.calls.some(([method]) => method === "session/usage" || method === "session/new"),
    ).toBe(false);

    act(() => useUi.getState().set({ statusPopover: { sessionId: "draft-session", kind: "mcp" } }));
    await screen.findByText("当前 workspace 未配置任何 MCP 服务。");
    expect(screen.getAllByRole("dialog")).toHaveLength(1);

    act(() =>
      useUi.getState().set({ statusPopover: { sessionId: "draft-session", kind: "agents" } }),
    );
    await screen.findByText("暂无 subagent。");
    expect(screen.getAllByRole("dialog")).toHaveLength(1);
  });
});
