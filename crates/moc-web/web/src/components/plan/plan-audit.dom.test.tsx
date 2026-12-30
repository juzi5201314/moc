import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { applyUpdate } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { PlanReviewSummary, SessionInfo } from "@/protocol/types";
import { approvePlan } from "@/store/actions";
import { useConnection } from "@/store/connection";
import * as lifecycle from "@/store/lifecycle";
import * as panels from "@/store/panel-actions";
import { usePlanReview } from "@/store/plan-review";
import { useTranscript } from "@/store/transcript";
import { PlanAudit } from "./plan-audit";
import { PlanExecuteMenu } from "./plan-execute-menu";
import { ReviewStatus } from "./plan-review-status";

const active: PlanReviewSummary = {
  review_id: "latest",
  plan_id: "plan",
  phase: "reviewing",
  started_at_ms: Date.now(),
  elapsed_ms: 228000,
  activity: "已发起模型请求，等待响应",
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
  usePlanReview.setState(usePlanReview.getInitialState());
  localStorage.removeItem("moc-web-last-plan-execution");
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
      sourceModel="test/planner:low"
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
  expect(ui.getByText(t("th.working"))).toBeTruthy();
  expect(ui.queryByText("已发起模型请求，等待响应")).toBeNull();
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

it("审查模型区分继承、角色默认和手动选择", async ({ onTestFinished }) => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const scroll = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");
  HTMLElement.prototype.scrollIntoView = vi.fn();
  const config = {
    agents: [],
    cwd: "/tmp",
    models: [{ id: "test/auditor", display_name: "auditor", thinking_levels: ["high"] }],
    model_levels: { "test/auditor": "high" },
  };
  useConnection.setState({ config });
  onTestFinished(() => {
    vi.unstubAllGlobals();
    if (scroll) Object.defineProperty(HTMLElement.prototype, "scrollIntoView", scroll);
    else Reflect.deleteProperty(HTMLElement.prototype, "scrollIntoView");
    useConnection.setState({ config: null });
  });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ reviews: [], reviewer_model: "inherit" });
  const panel = (sourceModel: string) => (
    <PlanAudit
      sessionId="session"
      sourceModel={sourceModel}
      plan={{
        plan_id: "plan",
        path: "local://plan.md",
        title: "计划",
        markdown: "",
        status: "submitted",
      }}
      disabled={false}
      readOnly={false}
      hasDrafts={false}
      jump={vi.fn()}
    />
  );
  const ui = render(panel("fusion:test/planner:low+test/worker:high"));
  const picker = ui.getByRole("button", { name: t("pr.model") });
  await waitFor(() => expect(picker.textContent).toBe("planner (inherit) · low"));
  ui.rerender(panel("test/other:medium"));
  expect(picker.textContent).toBe("other (inherit) · medium");
  fireEvent.click(picker);
  expect(await ui.findByRole("option", { name: "other (inherit) · medium" })).toBeTruthy();
  fireEvent.click(ui.getByRole("option", { name: "auditor" }));
  expect(picker.textContent).toBe("auditor · high");
  call.mockResolvedValue({ reviews: [], reviewer_model: "test/reviewer:high" });
  await act(async () => useConnection.setState({ config: { ...config } }));
  expect(picker.textContent).toBe("auditor · high");
  fireEvent.click(picker);
  fireEvent.click(await ui.findByRole("option", { name: "reviewer (default) · high" }));
  expect(picker.textContent).toBe("reviewer (default) · high");
  await act(async () => fireEvent.click(ui.getByRole("button", { name: t("pr.start") })));
  expect(call).toHaveBeenLastCalledWith("session/plan_review", {
    session_id: "session",
    plan_id: "plan",
    model: undefined,
    focus: undefined,
  });
});

it("正文默认收起用量，保留实时活动和非零待解决数", () => {
  const ui = render(
    <ReviewStatus sessionId="session" summary={{ ...active, open: 2 }} mode="inline" />,
  );
  expect(ui.getByText(t("th.working"))).toBeTruthy();
  expect(ui.getByText(`${t("pr.open")} 2`)).toBeTruthy();
  expect(ui.queryByText(t("pr.round_n", { n: 0 }))).toBeNull();
  expect(ui.queryByTitle(active.model)).toBeNull();
  fireEvent.click(ui.getByRole("button", { expanded: false }));
  expect(ui.getByTitle(active.model)).toBeTruthy();
  expect(ui.getByTitle("$3.3356").textContent).toBe("$3.34");
});

it("正文和面板共享审查者的实时动作，下一次模型请求保留完成态，修订时切回主会话", async () => {
  const session: SessionInfo = {
    id: "session",
    title: "计划",
    cwd: "/tmp",
    model: active.model,
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: true,
    engine_locked: false,
    fast_mode: false,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
  const read = { tool_call_id: "read-1", name: "read", arguments: '{"path":"src/check.rs"}' };
  const call = vi.spyOn(rpc, "call").mockResolvedValue({
    subscription_id: "review-sub",
    epoch: 1,
    seq: 1,
    read_only: true,
    snapshot: {
      type: "inline",
      snapshot: {
        session: { ...session, id: "reviewer", parent_session_id: session.id },
        read_only: true,
        plugins: [],
        active_operation: {
          kind: "prompt",
          phase: "running",
          operation_id: "op",
          started_at_ms: 1,
          prompt_id: "review",
          active_tools: [{ ...read, status: "running" }],
        },
      },
    },
  });
  useConnection.setState({ status: "online" });
  const transcript = useTranscript.getState();
  transcript.ensureView(session);
  const status = (summary: PlanReviewSummary) => (
    <>
      <ReviewStatus sessionId={session.id} summary={summary} mode="inline" />
      <ReviewStatus sessionId={session.id} summary={summary} />
    </>
  );
  const ui = render(status(active));
  await waitFor(() => expect(ui.getAllByText("Reading check.rs")).toHaveLength(2));
  expect(call).toHaveBeenCalledWith(
    "session/attach",
    expect.objectContaining({ session_id: "reviewer", mode: "observe" }),
  );
  act(() => {
    transcript.mutate("reviewer", (view) => {
      applyUpdate(view, {
        ...read,
        type: "tool_finished",
        prompt_id: "review",
        status: "completed",
        result: { tool_call_id: read.tool_call_id, content: "", is_error: false },
      });
      applyUpdate(view, { type: "generation_started", prompt_id: "review" });
    });
  });
  ui.rerender(status({ ...active, activity: "正在接收模型响应" }));
  await waitFor(() => expect(ui.getAllByText("Read check.rs")).toHaveLength(2));
  expect(ui.queryByText("正在接收模型响应")).toBeNull();
  expect(call.mock.calls.filter(([method]) => method === "session/attach")).toHaveLength(1);

  transcript.mutate(session.id, (view) => {
    applyUpdate(view, {
      type: "prompt_started",
      prompt_id: "revision",
      model: session.model,
      at_ms: 2,
    });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "revision",
      tool_call_id: "edit-1",
      name: "edit",
      arguments: '{"path":"plan.md"}',
    });
  });
  ui.rerender(status({ ...active, phase: "revising" }));
  expect(ui.getAllByText("Editing plan.md")).toHaveLength(2);
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("session/detach", {
      session_id: "reviewer",
      subscription_id: "review-sub",
    }),
  );
  expect(useTranscript.getState().bySession.reviewer).toBeUndefined();
  expect(useTranscript.getState().activity.reviewer).toBeUndefined();
  ui.rerender(status({ ...active, phase: "passed" }));
  expect(ui.queryByText("Editing plan.md")).toBeNull();
  transcript.drop(session.id);
  useConnection.setState({ status: "offline" });
});

it("补充和风险执行保留原提交标识，执行前必须二次确认", async () => {
  const summary: PlanReviewSummary = {
    ...active,
    phase: "needs_input",
    round: 3,
    checks: { needs_input: 1, verified: 0, dismissed: 0, pending: 0, acceptance: 1 },
  };
  const action = {
    session_id: "session",
    plan_id: "plan",
    review_id: "latest",
    version: 2,
    round: 3,
    submission: "entry",
    checkpoint: "cp",
  };
  const risk = {
    action,
    summary,
    rounds: [
      {
        round: 3,
        summary: "核对私有部署",
        arbitration: true,
        limitations: [],
        findings: [],
        checks: [
          {
            id: "P1",
            status: "needs_input" as const,
            scope: "fact" as const,
            claim: "部署支持",
            impact: "启动失败",
            basis: "公开文档不足",
            question: "部署策略？",
          },
        ],
      },
    ],
  };
  const call = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce({ reviews: [risk] })
    .mockResolvedValue({ ...summary, phase: "revising" });
  const props = {
    sessionId: "session",
    sourceModel: "test/planner:low",
    plan: {
      plan_id: "plan",
      version: 2,
      title: "方案",
      markdown: "计划",
      path: "local://plan.md",
      status: "submitted" as const,
    },
    latest: summary,
    disabled: false,
    readOnly: false,
    hasDrafts: false,
    jump: vi.fn(),
  };
  const ui = render(<PlanAudit {...props} />);
  const field = await ui.findByLabelText(t("pr.supplement"));
  expect(ui.getAllByText("部署策略？").length).toBeGreaterThan(0);
  fireEvent.change(field, { target: { value: "仅限内网" } });
  await act(async () => fireEvent.click(ui.getByRole("button", { name: t("pr.continue") })));
  expect(call).toHaveBeenLastCalledWith("session/plan_review", {
    session_id: "session",
    plan_id: "plan",
    supplement: { action, text: "仅限内网" },
  });
  ui.rerender(<PlanAudit {...props} readOnly />);
  expect(ui.queryByLabelText(t("pr.supplement"))).toBeNull();
  const onExecute = vi.fn();
  ui.rerender(
    <PlanExecuteMenu
      sourceEngine="standard"
      sourceModel="test/model"
      disabled={false}
      busy={false}
      risk={risk}
      onExecute={onExecute}
    />,
  );
  fireEvent.click(ui.getByRole("button", { name: t("pr.accept_run") }));
  expect(onExecute).not.toHaveBeenCalled();
  fireEvent.click(await ui.findByRole("button", { name: t("pr.confirm_run") }));
  expect(onExecute).toHaveBeenCalledWith("execute", undefined, undefined, action);

  act(() => usePlanReview.setState({ lastExecution: "execute_compacted" }));
  fireEvent.click(ui.getByRole("button", { name: t("pr.accept_compact_run") }));
  expect(onExecute).toHaveBeenCalledTimes(1);
  fireEvent.click(await ui.findByRole("button", { name: t("pr.confirm_run") }));
  expect(onExecute).toHaveBeenLastCalledWith("execute_compacted", undefined, undefined, action);
});

it("计划主按钮跨会话沿用上次成功的执行方式，失败、放弃和恢复不覆盖选择", async () => {
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ session_id: "new" });
  vi.spyOn(lifecycle, "openSession").mockResolvedValue();
  const menu = (id: string) => (
    <PlanExecuteMenu
      key={id}
      sourceEngine="standard"
      sourceModel="test/model"
      disabled={false}
      busy={false}
      onExecute={(...args) => approvePlan(id, "plan", ...args)}
    />
  );
  const ui = render(menu("first"));
  expect(ui.getByRole("button", { name: t("pr.approve_run") })).toBeTruthy();
  fireEvent.click(ui.getByRole("button", { name: t("pr.more_run") }));
  const compact = await ui.findByText(t("pr.compact_run"));
  await act(async () => fireEvent.click(compact));
  await approvePlan("other", "plan", "reject");
  await approvePlan("other", "plan", "restore");
  call.mockRejectedValueOnce(new Error("提交失败"));
  await expect(approvePlan("other", "plan", "execute")).rejects.toThrow("提交失败");

  ui.rerender(menu("second"));
  await act(async () => fireEvent.click(ui.getByRole("button", { name: t("pr.compact_run") })));
  expect(call).toHaveBeenLastCalledWith("session/plan_approve", {
    session_id: "second",
    plan_id: "plan",
    action: "execute_compacted",
    auto_execute: true,
  });
  await act(() => approvePlan("other", "plan", "execute_new_session", "ptc", "test/other"));
  await act(async () => fireEvent.click(ui.getByRole("button", { name: t("pr.run_new_title") })));
  expect(call).toHaveBeenLastCalledWith("session/plan_approve", {
    session_id: "second",
    plan_id: "plan",
    action: "execute_new_session",
    execution_engine: "standard",
    auto_execute: true,
  });

  vi.resetModules();
  const reloaded = await import("@/store/plan-review");
  expect(reloaded.usePlanReview.getState().lastExecution).toBe("execute_new_session");
  fireEvent.click(ui.getByRole("button", { name: t("pr.more_run") }));
  const approve = await ui.findByText(t("pr.approve_run"));
  await act(async () => fireEvent.click(approve));
  ui.rerender(menu("third"));
  expect(ui.getByRole("button", { name: t("pr.approve_run") })).toBeTruthy();
});
