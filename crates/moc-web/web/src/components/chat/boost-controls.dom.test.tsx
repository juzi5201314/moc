import { cleanup, fireEvent, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { isManagedSubagent } from "@/lib/subagents";
import { applyUpdate } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { BoostSummary } from "@/protocol/types.gen";
import { useTranscript } from "@/store/transcript";
import { BoostAbandon, boostLabel } from "./boost-controls";

const sessionId = "boost-control";
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useTranscript.getState().drop(sessionId);
});

it("接力只可观察；恢复放弃需确认，过期的确认不影响新任务", () => {
  const call = vi.spyOn(rpc, "call").mockResolvedValue({});
  const summary: BoostSummary = {
    task_id: "one",
    phase: "improve",
    kind: "code",
    round: 2,
    max_rounds: 3,
    suspended: "interrupted",
  };
  expect(boostLabel(summary)).toBe("Boost · Code · 2/3 · Improve");
  expect(boostLabel({ ...summary, max_rounds: 0 })).toBe("Boost · Code · 2 · Improve");
  expect(isManagedSubagent({ preset: "boost-worker" })).toBe(true);
  expect(isManagedSubagent({ preset: "boost-improver" })).toBe(true);
  useTranscript.getState().ensureView({
    id: sessionId,
    title: "Boost",
    cwd: "/tmp",
    model: "test/model",
    created_at_ms: 1,
    updated_at_ms: 1,
    plan_active: false,
    grill: "off",
  });
  const update = (boost: BoostSummary | null) =>
    useTranscript
      .getState()
      .mutate(sessionId, (view) => applyUpdate(view, { type: "boost_changed", boost }));
  update(summary);
  const ui = render(<BoostAbandon sessionId={sessionId} taskId="one" disabled={false} />);
  fireEvent.click(ui.getByText(t("boost.abandon")));
  expect(call).not.toHaveBeenCalled();
  update({ ...summary, task_id: "two" });
  fireEvent.click(ui.getByText(t("common.confirm")));
  expect(call).not.toHaveBeenCalled();
  ui.rerender(<BoostAbandon sessionId={sessionId} taskId="two" disabled={false} />);
  fireEvent.click(ui.getByText(t("boost.abandon")));
  fireEvent.click(ui.getByText(t("common.cancel")));
  expect(call).not.toHaveBeenCalled();
  fireEvent.click(ui.getByText(t("boost.abandon")));
  fireEvent.click(ui.getByText(t("common.confirm")));
  expect(call).toHaveBeenCalledWith("boost/abandon", { session_id: sessionId, task_id: "two" });
  update(null);
  expect(useTranscript.getState().bySession[sessionId]?.boost).toBeNull();
});
