import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { PlanInfo, PlanStrategy, SessionPlanContractResult } from "@/protocol/types";
import { approvalFields, useContracts } from "@/store/plan-contract";
import { PlanStrategyBar } from "./plan-strategy";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useContracts.setState({ entries: {} });
});
const strategies: PlanStrategy[] = ["normal", "boost", "swarm", "turbo"];
it.each(strategies)("推荐 %s 时只标出对应按钮，手动选择与版本隔离", async (recommended) => {
  const plan: PlanInfo = {
    plan_id: "v1",
    title: "验收",
    markdown: "检查",
    path: "local://v1.md",
    version: 1,
    status: "submitted",
  };
  const data: SessionPlanContractResult = {
    planning_strategy: "boost",
    sequence: 1,
    available: strategies,
    approvals: [
      {
        snapshot: "frozen",
        contract: {
          plan_id: "v1",
          source_session_id: "s",
          version: 1,
          planning_strategy: "boost",
          recommended_execution_strategy: recommended,
          decisions: [],
          requirements: "核验",
          acceptance: [{ line: 1, step: "检查", expected: "成功" }],
        },
      },
    ],
  };
  vi.spyOn(rpc, "call").mockResolvedValue(data);
  const view = render(
    <TooltipProvider>
      <PlanStrategyBar sessionId="s" plan={plan} busy={false} onJump={() => {}} />
    </TooltipProvider>,
  );
  await waitFor(() => expect(view.container.querySelectorAll("fieldset button")).toHaveLength(4));
  expect(view.container.querySelector("summary")?.textContent).toBe(`${t("pr.criteria")} (1)`);
  const group = view.container.querySelector("fieldset") as HTMLFieldSetElement;
  const buttons = group.querySelectorAll("button");
  const suggested = buttons[strategies.indexOf(recommended)];
  expect(group.classList.contains("bg-muted")).toBe(false);
  const checkSelection = (index: number) => {
    expect(group.querySelectorAll(".plan-recommendation")).toHaveLength(1);
    expect(suggested.querySelector(".plan-recommendation")).not.toBeNull();
    expect(group.querySelector('[aria-pressed="true"]')).toBe(buttons[index]);
    expect(group.querySelector(".bg-accent")).toBe(buttons[index]);
    expect(buttons[index].className).not.toContain("bg-background");
  };
  checkSelection(0);
  fireEvent.focus(suggested);
  await waitFor(() => expect(view.getByRole("tooltip").textContent).toBe(t("pr.recommended")));
  checkSelection(0);
  fireEvent.click(buttons[2]);
  checkSelection(2);
  expect(approvalFields("s", "v1")).toEqual({
    execution_strategy: "swarm",
    approval_snapshot: "frozen",
  });
  expect(approvalFields("s", "v2")).toEqual({});
  expect(approvalFields("other", "v1")).toEqual({});
});
