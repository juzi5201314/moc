import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { AgentInfo, SessionInfo } from "@/protocol/types";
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
});

it("Overview Panel 展示排序后的 Subagents 与 Artifacts，点击子代理条目直达 Full View 且无 Full View 按钮", async () => {
  const view = createView(sessionInfo);
  view.agents = {
    "ag-done": makeAgent("ag-done", "Fix tests", "completed", 5000),
    "ag-run": makeAgent("ag-run", "Audit auth", "running", 4000),
    "ag-fail": makeAgent("ag-fail", "Check migration", "failed", 3000),
  };
  useTranscript.setState({ bySession: { [sessionInfo.id]: view } });

  vi.spyOn(rpc, "call").mockImplementation(((method: string, params?: { uri?: string }) => {
    if (method === "agent/list") {
      return Promise.resolve({ agents: Object.values(view.agents), roles: [] });
    }
    if (method === "resource/list" && params?.uri === "artifact://artifacts") {
      return Promise.resolve({
        uri: "artifact://artifacts",
        truncated: false,
        entries: [{ name: "report.md", uri: "artifact://artifacts/report.md", kind: "file" }],
      });
    }
    if (method === "resource/list" && params?.uri === "artifact://widgets") {
      return Promise.resolve({ uri: "artifact://widgets", truncated: false, entries: [] });
    }
    return Promise.resolve({});
  }) as typeof rpc.call);

  const screen = render(<OverviewPanel sessionId={sessionInfo.id} />, {
    wrapper: TooltipProvider,
  });

  fireEvent.click(screen.getByRole("button", { name: /Toggle Overview Panel/i }));

  await waitFor(() => {
    expect(screen.getByText("report.md")).toBeTruthy();
  });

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

  // 点击子代理条目直接进入 Full View 并关闭 Overview 浮层。
  fireEvent.click(runEl);
  expect(useUi.getState().focusedAgents[sessionInfo.id]).toEqual(["ag-run"]);
  expect(useUi.getState().overviewOpen).toBe(false);

  screen.unmount();
});
