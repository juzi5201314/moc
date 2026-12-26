import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { AgentInfo, SessionInfo } from "@/protocol/types";
import { useComposer } from "@/store/composer";
import { useFiles } from "@/store/files";
import { useTranscript } from "@/store/transcript";
import { clearSubagentFocus, useUi } from "@/store/ui";
import { OverviewPanel } from "./overview-panel";

const sessionInfo: SessionInfo = {
  id: "ses-ov",
  title: "Refactor auth",
  model: "test/model",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/tmp/moc",
  created_at_ms: 1000,
  updated_at_ms: 2000,
};

function makeAgent(
  id: string,
  title: string,
  status: AgentInfo["status"],
  updated: number,
): AgentInfo {
  return {
    id,
    parent_id: sessionInfo.id,
    title,
    model: "test/model",
    cwd: "/tmp/moc",
    preset: id === "ag-run" ? "explorer" : null,
    status,
    created_at_ms: 1000,
    updated_at_ms: updated,
    last_message: `Activity for ${title}`,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  clearSubagentFocus(sessionInfo.id);
  useUi.setState({ overviewOpen: false, focusedAgents: {} });
  useTranscript.setState({ bySession: {} });
  useFiles.setState({ bySession: {} });
  useComposer.setState({ drafts: {}, pending: {} });
});

it("Overview Panel 展示排序后的 Subagents 与自然语言 Artifacts，点击子代理条目直达 Full View 且无 Full View 按钮", async () => {
  const view = createView(sessionInfo);
  view.agents = {
    "ag-done": makeAgent("ag-done", "Fix tests", "completed", 5000),
    "ag-run": makeAgent("ag-run", "Audit auth", "running", 4000),
    "ag-fail": makeAgent("ag-fail", "Check migration", "failed", 3000),
  };
  view.plans = [
    {
      plan_id: "plan_draft",
      title: "状态栏交互改造计划",
      path: "local://plan_draft.md",
      markdown: "# 状态栏交互改造计划",
      status: "draft",
      version: 0,
    },
  ];
  view.blocks = [
    {
      kind: "text",
      id: "t1",
      text: [
        '```widget src="artifact://widgets/session-status-layouts.html" title="会话状态栏布局对比"',
        "```",
        "",
        "请查看 ![性能对比图](artifact://artifacts/perf-chart.png) 与 [artifact://artifacts/plain-notes.md](artifact://artifacts/plain-notes.md)。",
      ].join("\n"),
    },
  ];
  useTranscript.setState({ bySession: { [sessionInfo.id]: view } });

  vi.spyOn(rpc, "call").mockImplementation(((method: string, params?: { uris?: string[] }) => {
    if (method === "agent/list") {
      return Promise.resolve({ agents: Object.values(view.agents), roles: [] });
    }
    if (method === "resource/list_batch") {
      const results = new Map<string, unknown>([
        [
          "artifact://artifacts",
          {
            uri: "artifact://artifacts",
            truncated: false,
            entries: [
              {
                name: "report.md",
                title: "架构调研报告",
                uri: "artifact://artifacts/report.md",
                kind: "file",
                modified_ms: 3000,
              },
              {
                name: "perf-chart.png",
                uri: "artifact://artifacts/perf-chart.png",
                kind: "file",
                modified_ms: 1000,
              },
              {
                name: "plain-notes.md",
                uri: "artifact://artifacts/plain-notes.md",
                kind: "file",
                modified_ms: 500,
              },
            ],
          },
        ],
        [
          "artifact://widgets",
          {
            uri: "artifact://widgets",
            truncated: false,
            entries: [
              {
                name: "session-status-layouts.html",
                title: "HTML 原始标题",
                uri: "artifact://widgets/session-status-layouts.html",
                kind: "file",
                modified_ms: 2000,
              },
            ],
          },
        ],
      ]);
      return Promise.resolve({
        items: (params?.uris ?? []).map((uri) => ({
          uri,
          result: results.get(uri) ?? { uri, truncated: false, entries: [] },
        })),
      });
    }
    return Promise.resolve({});
  }) as typeof rpc.call);

  const screen = render(<OverviewPanel sessionId={sessionInfo.id} />, {
    wrapper: TooltipProvider,
  });

  fireEvent.click(screen.getByRole("button", { name: /Toggle Overview Panel/i }));

  await waitFor(() => {
    expect(screen.getByText("架构调研报告")).toBeTruthy();
  });

  // 全部面向用户的工件均不直接暴露原始文件名，真实 URI 保留在 tooltip 中。
  expect(screen.queryByText("report.md")).toBeNull();
  expect(screen.queryByText("session-status-layouts.html")).toBeNull();
  expect(screen.queryByText("perf-chart.png")).toBeNull();
  expect(screen.queryByText("plain-notes.md")).toBeNull();

  const planEl = screen.getByText("状态栏交互改造计划");
  const reportEl = screen.getByText("架构调研报告");
  const widgetEl = screen.getByText("会话状态栏布局对比");
  const imageEl = screen.getByText("性能对比图");
  const fallbackEl = screen.getByText("Plain notes");

  // Plan 显示 Draft 状态且置顶，其余工件按 modified_ms 倒序排列：report(3000) → widget(2000) → image(1000) → fallback(500)。
  expect(screen.getByText("Draft")).toBeTruthy();
  expect(screen.getAllByText("Doc")).toHaveLength(2);
  expect(screen.getByText("Widget")).toBeTruthy();
  expect(screen.getByText("Image")).toBeTruthy();
  expect(planEl.compareDocumentPosition(reportEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(
    reportEl.compareDocumentPosition(widgetEl) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(widgetEl.compareDocumentPosition(imageEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(
    imageEl.compareDocumentPosition(fallbackEl) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(widgetEl.closest("button")?.getAttribute("title")).toBe(
    "artifact://widgets/session-status-layouts.html",
  );
  // 服务端返回的自然语言标题同步缓存到 files store，供右侧工作台标签复用。
  expect(
    useFiles.getState().bySession[sessionInfo.id]?.resourceTitles?.[
      "artifact://artifacts/report.md"
    ],
  ).toBe("架构调研报告");

  // 不出现冗余 Full View 按钮，状态摘要只报活跃/异常态不重复汇报 done。
  expect(screen.queryByText(/Full View/i)).toBeNull();
  expect(screen.getByText(/1 running · 1 failed/)).toBeTruthy();
  expect(screen.queryByText(/\bdone\b/i)).toBeNull();

  // Subagents 按 Running → Failed → Completed 排序。
  const runEl = screen.getByText("Audit auth");
  const failEl = screen.getByText("Check migration");
  const doneEl = screen.getByText("Fix tests");
  expect(runEl.compareDocumentPosition(failEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  expect(failEl.compareDocumentPosition(doneEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

  // 悬停引用按钮将工件 URI 直接插入输入框草稿并关闭 Overview 浮层。
  const quoteButtons = screen.getAllByRole("button", { name: /Quote in chat|引用到输入框/i });
  fireEvent.click(quoteButtons[0]);
  expect(useComposer.getState().drafts[sessionInfo.id]?.text).toBe("local://plan_draft.md ");
  expect(useUi.getState().overviewOpen).toBe(false);

  // 重新打开后点击子代理条目直接进入 Full View 并关闭 Overview 浮层。
  fireEvent.click(screen.getByRole("button", { name: /Toggle Overview Panel/i }));
  fireEvent.click(screen.getByText("Audit auth"));
  expect(useUi.getState().focusedAgents[sessionInfo.id]).toEqual(["ag-run"]);
  expect(useUi.getState().overviewOpen).toBe(false);

  screen.unmount();
});

it("Overview Panel 隐藏蜂群成员的 Retry/Stop 按钮，且归档蜂群成员沉底不计入 failed", async () => {
  const view = createView(sessionInfo);
  const swarmFailed: AgentInfo = {
    ...makeAgent("sw-fail", "swarm-worker-active", "failed", 4000),
    preset: "swarm-execute",
  };
  const swarmArchived: AgentInfo = {
    ...makeAgent("sw-dead", "swarm-worker-killed", "archived", 6000),
    preset: "swarm-execute",
  };
  const swarmDone: AgentInfo = {
    ...makeAgent("sw-done", "swarm-worker-new", "completed", 5000),
    preset: "swarm-execute",
  };
  const plainFailed: AgentInfo = {
    ...makeAgent("ag-plain-fail", "plain-subagent", "failed", 3000),
    preset: null,
  };
  view.agents = {
    [swarmFailed.id]: swarmFailed,
    [swarmArchived.id]: swarmArchived,
    [swarmDone.id]: swarmDone,
    [plainFailed.id]: plainFailed,
  };
  useTranscript.setState({ bySession: { [sessionInfo.id]: view } });

  vi.spyOn(rpc, "call").mockImplementation(((method: string) => {
    if (method === "agent/list") {
      return Promise.resolve({ agents: Object.values(view.agents), roles: [] });
    }
    if (method === "resource/list_batch") {
      return Promise.resolve({ items: [] });
    }
    return Promise.resolve({});
  }) as typeof rpc.call);

  const screen = render(<OverviewPanel sessionId={sessionInfo.id} />, {
    wrapper: TooltipProvider,
  });
  fireEvent.click(screen.getByRole("button", { name: /Toggle Overview Panel/i }));

  await waitFor(() => {
    expect(screen.getByText("swarm-worker-killed")).toBeTruthy();
  });

  // 归档蜂群成员排在已完成替代者之后，且不计入 failed 计数（仅 2 个 failed：sw-fail 与 ag-plain-fail）。
  expect(screen.getByText(/2 failed/)).toBeTruthy();
  const doneEl = screen.getByText("swarm-worker-new");
  const archivedEl = screen.getByText("swarm-worker-killed");
  expect(
    doneEl.compareDocumentPosition(archivedEl) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();

  // 仅普通失败子代理展示 Retry 按钮；蜂群成员统一交由蜂群看板管理，不渲染普通 Retry 按钮。
  const retryButtons = screen.getAllByRole("button", { name: /^Retry$|^重试$/i });
  expect(retryButtons).toHaveLength(1);
  expect(retryButtons[0].closest("li")?.textContent).toContain("plain-subagent");

  screen.unmount();
});
