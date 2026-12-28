import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { PlanReviewSummary } from "@/protocol/types";
import * as panels from "@/store/panel-actions";
import { PlanAudit } from "./plan-audit";
import { ReviewStatus } from "./plan-review-status";

const active: PlanReviewSummary = {
  review_id: "latest",
  plan_id: "plan",
  phase: "reviewing",
  started_at_ms: Date.now(),
  elapsed_ms: 228000,
  activity: "正在核对代码",
  detail: "",
  model: "test/model:high",
  agent_id: "reviewer",
  round: 0,
  open: 0,
  resolved: 0,
  suggestions: 0,
  tokens: 1944978,
  cost_microusd: 3335600,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("审查面板只展示一次最新进度，历史、子代理和停止操作互不触发", async () => {
  const previous = { ...active, review_id: "previous", phase: "cancelled", detail: "上次记录" };
  const call = vi.spyOn(rpc, "call").mockResolvedValue({
    reviews: [
      { summary: previous, rounds: [] },
      { summary: { ...active, activity: "更早的进度" }, rounds: [] },
    ],
  });
  const navigate = vi.spyOn(panels, "navigateToSubagent").mockImplementation(() => {});
  const ui = render(
    <PlanAudit
      sessionId="session"
      plan={{
        plan_id: "plan",
        path: "local://plan.md",
        title: "计划",
        markdown: "",
        status: "submitted",
      }}
      latest={active}
      disabled
      readOnly={false}
      hasDrafts={false}
      jump={vi.fn()}
    />,
  );
  const previousButton = await ui.findByRole("button", { expanded: false });
  expect(ui.getByText("正在核对代码")).toBeTruthy();
  expect(ui.queryByText("更早的进度")).toBeNull();
  expect(ui.queryByText("上次记录")).toBeNull();
  fireEvent.click(ui.getByRole("button", { name: t("pr.view_agent") }));
  expect(navigate).toHaveBeenCalledWith("session", "reviewer");
  expect(ui.getByTitle("$3.3356")).toBeTruthy();
  fireEvent.click(previousButton);
  expect(ui.getByText("上次记录")).toBeTruthy();
  await act(async () => {
    fireEvent.click(ui.getByRole("button", { name: t("pr.cancel") }));
  });
  expect(call).toHaveBeenLastCalledWith("session/plan_review_cancel", {
    session_id: "session",
    review_id: active.review_id,
  });
});

it("正文默认收起用量，保留实时活动和非零待解决数", () => {
  const ui = render(
    <ReviewStatus sessionId="session" summary={{ ...active, open: 2 }} mode="inline" />,
  );
  expect(ui.getByText("正在核对代码")).toBeTruthy();
  expect(ui.getByText(`${t("pr.open")} 2`)).toBeTruthy();
  expect(ui.queryByText(t("pr.round_n", { n: 0 }))).toBeNull();
  expect(ui.queryByTitle(active.model)).toBeNull();
  fireEvent.click(ui.getByRole("button", { expanded: false }));
  expect(ui.getByTitle(active.model)).toBeTruthy();
  expect(ui.getByTitle("$3.3356").textContent).toBe("$3.34");
});
