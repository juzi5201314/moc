import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { GrillDecision, GrillIntensity, SessionInfo } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";
import { GrillBar } from "./grill-bar";

const SESSION_ID = "grill-session";

function seedSession(
  planActive: boolean,
  grill: GrillIntensity,
  decisions: GrillDecision[] = [],
): void {
  const info: SessionInfo = {
    id: SESSION_ID,
    title: "Grill test",
    cwd: "/tmp/demo",
    model: "gpt-test",
    engine: "standard",
    engine_locked: false,
    permission: "workspace",
    autonomy: "default",
    plan_active: planActive,
    grill,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
  const view = createView(info);
  view.grillDecisions = decisions;
  useTranscript.setState({ bySession: { [SESSION_ID]: view } });
}

function makeDecisions(count: number): GrillDecision[] {
  return Array.from({ length: count }, (_, idx) => ({
    id: `q_${idx + 1}`,
    topic: `Topic${idx + 1}`,
    value: `Val${idx + 1}`,
    question: `Full question number ${idx + 1}?`,
    answer: `Full answer number ${idx + 1}`,
  }));
}

beforeEach(() => {
  useTranscript.setState({ bySession: {} });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("plan 未激活或关闭且无决策时不渲染", () => {
  seedSession(false, "off");
  const { container, rerender } = render(
    <TooltipProvider>
      <GrillBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  expect(container.querySelector('[data-slot="grill-bar"]')).toBeNull();

  seedSession(true, "off", []);
  rerender(
    <TooltipProvider>
      <GrillBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  expect(container.querySelector('[data-slot="grill-bar"]')).toBeNull();
});

it("大量决策时仅显示最新短签，早期项折叠到 +N 浮层并支持搜索与展开完整问答", () => {
  seedSession(true, "balanced", makeDecisions(16));
  const { getByLabelText, getByPlaceholderText, getByText, queryByText } = render(
    <TooltipProvider>
      <GrillBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );

  // 最新项可见且仅展示短签（不直接泄露长问题句子）。
  expect(getByText("Val16")).toBeTruthy();
  expect(queryByText("Full question number 16?")).toBeNull();

  // 打开折叠浮层：超过 10 条时自动出现搜索框，可过滤并点击展开完整问答。
  fireEvent.click(getByLabelText(t("grill.decisions_overflow", { n: 16 })));
  const search = getByPlaceholderText(t("grill.search_placeholder"));
  fireEvent.change(search, { target: { value: "Topic3" } });
  expect(getByText("Topic3")).toBeTruthy();
  expect(queryByText("Topic16")).toBeNull();

  fireEvent.click(getByText("Topic3"));
  expect(getByText("Full question number 3?")).toBeTruthy();
  expect(getByText("Full answer number 3")).toBeTruthy();
});

it("右侧强度菜单支持点击即时调用 session/set_grill 热切换", async () => {
  seedSession(true, "balanced", makeDecisions(2));
  const callSpy = vi.spyOn(rpc, "call").mockResolvedValue({
    id: SESSION_ID,
    title: "Grill test",
    cwd: "/tmp/demo",
    model: "gpt-test",
    engine: "standard",
    engine_locked: false,
    permission: "workspace",
    autonomy: "default",
    plan_active: true,
    grill: "deep",
    created_at_ms: 0,
    updated_at_ms: 0,
  });

  const { getByRole, getByText } = render(
    <TooltipProvider>
      <GrillBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );

  fireEvent.click(
    getByRole("button", { name: `${t("grill.label")} · ${t("grill.level.balanced")}` }),
  );
  fireEvent.click(getByText(t("grill.level.deep")));

  await waitFor(() => {
    expect(callSpy).toHaveBeenCalledWith("session/set_grill", {
      session_id: SESSION_ID,
      intensity: "deep",
    });
  });
});
