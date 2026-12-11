// 顶栏 workflow 模式徽标：仅激活时出现；空闲可退出，有活跃 run 时禁用退出。

import { fireEvent, render, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";

const { activate, flags } = vi.hoisted(() => ({
  activate: vi.fn((_sessionId: string, _active?: boolean) => Promise.resolve({})),
  flags: { active: true, runs: 0 },
}));

vi.mock("@/store/workflow", () => ({
  workflowActivate: activate,
  selectWorkflowBadges: () => ({ approvals: 0, runs: flags.runs }),
  useWorkflow: (selector: (state: unknown) => unknown) => selector({}),
}));

vi.mock("@/store/panel-actions", () => ({ openWorkflowRunsTab: vi.fn() }));

vi.mock("@/store/transcript", () => ({
  useTranscript: (
    selector: (s: {
      bySession: Record<string, { readOnly: boolean; info: { workflow_active: boolean } }>;
    }) => unknown,
  ) =>
    selector({
      bySession: { s1: { readOnly: false, info: { workflow_active: flags.active } } },
    }),
}));

import { WorkflowModeBadge } from "./workflow-mode-badge";

describe("WorkflowModeBadge", () => {
  beforeEach(() => {
    useI18n.setState({ locale: "en" });
    activate.mockClear();
    flags.active = true;
    flags.runs = 0;
  });

  it("is hidden outside workflow mode", () => {
    flags.active = false;
    const { container } = render(<WorkflowModeBadge sessionId="s1" />);
    expect(container.textContent).toBe("");
  });

  it("leaves workflow mode when idle", async () => {
    const view = render(<WorkflowModeBadge sessionId="s1" />);
    fireEvent.click(view.getByText("workflow"));
    fireEvent.click(await view.findByRole("button", { name: "Exit" }));
    await waitFor(() => expect(activate).toHaveBeenCalledWith("s1", false));
  });

  it("blocks leaving while a run is active", async () => {
    flags.runs = 1;
    const view = render(<WorkflowModeBadge sessionId="s1" />);
    fireEvent.click(view.getByTitle("Workflow mode"));
    const exit = await view.findByRole("button", { name: "Exit" });
    expect(exit).toHaveProperty("disabled", true);
    expect(view.getByText(/1 running/)).toBeTruthy();
  });
});
