import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { applyUpdate, createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { GrillDecision, GrillIntensity, SessionInfo } from "@/protocol/types";
import { useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { togglePlanMode } from "@/store/lifecycle";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { ComposerBar } from "./composer-bar";

const SESSION_ID = "grill-session";

function seedSession(
  planActive: boolean,
  grill: GrillIntensity,
  decisions: GrillDecision[] = [],
): SessionInfo {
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
  return info;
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

function mount(sessionId = SESSION_ID) {
  return render(<ComposerBar sessionId={sessionId} inline={sessionId === "draft-session"} />, {
    wrapper: TooltipProvider,
  });
}

function levelName(level: GrillIntensity) {
  return `${t("grill.label")} · ${t(`grill.level.${level}`)}`;
}

beforeEach(() => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  HTMLElement.prototype.scrollIntoView = vi.fn();
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  useTranscript.setState({ bySession: {}, asks: {} });
  useConnection.setState({
    commands: [
      {
        name: "plan",
        description: "Plan",
        aliases: [],
        usage: "[prompt]",
        group: "mode",
        needsSession: false,
        availableDuringTask: false,
        availableInSide: false,
        params: [{ name: "prompt", kind: "text", required: false, description: "Prompt" }],
      },
    ],
  });
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useComposer.setState({ drafts: {}, pending: {} });
  useSessions.setState({ draftSession: null });
  useConnection.setState({ commands: [] });
});

it("欢迎页从 /plan 胶囊出现起即可选档，移除胶囊不进入 Plan，也不沿用上次预选", async () => {
  const id = "draft-session";
  useSessions.setState({
    draftSession: {
      cwd: "/tmp/demo",
      engine: "standard",
      permission: "workspace",
      autonomy: "default",
      plan: false,
      fast: false,
    },
  });
  const call = vi.spyOn(rpc, "call");
  const view = mount(id);
  const edit = (text: string) => act(() => useComposer.getState().setText(id, text));
  edit("正文提到 /plan");
  expect(view.queryByLabelText(levelName("off"))).toBeNull();
  edit("/plan ");
  fireEvent.click(view.getByLabelText(levelName("off")));
  fireEvent.click(view.getByText(t("grill.level.quick")));
  expect(view.getByLabelText(levelName("quick"))).toBeTruthy();
  expect(useSessions.getState().draftSession?.plan).toBe(false);
  edit("");
  expect(view.container.querySelector('[data-slot="grill-bar"]')).toBeNull();
  edit("/plan ");
  fireEvent.click(view.getByLabelText(levelName("off")));
  fireEvent.click(view.getByText(t("grill.level.deep")));
  const editor = await waitFor(() => {
    const node = view.container.querySelector(".cm-content");
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  fireEvent.keyDown(editor, { key: "Enter" });
  expect(useSessions.getState().draftSession).toMatchObject({ plan: true, grill: "deep" });
  expect(view.getByLabelText(levelName("deep"))).toBeTruthy();
  fireEvent.click(view.getByLabelText(levelName("deep")));
  fireEvent.click(view.getByText(t("grill.level.off")));
  expect(useSessions.getState().draftSession).toMatchObject({ plan: true, grill: "off" });
  expect(view.getByLabelText(levelName("off"))).toBeTruthy();
  await act(() => togglePlanMode(id, false));
  expect(view.container.querySelector('[data-slot="grill-bar"]')).toBeNull();
  expect(call).not.toHaveBeenCalledWith("session/new", expect.anything());
  expect(call).not.toHaveBeenCalledWith("session/set_grill", expect.anything());
});

it("/plan 的预选档位随首条提示原子提交，清空输入后到首个 ask 前仍可见", async () => {
  seedSession(false, "off");
  const prompt = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "session/prompt") return prompt.promise;
    return {};
  });
  useComposer.getState().setText(SESSION_ID, "/plan ");
  const view = mount();
  fireEvent.click(view.getByLabelText(levelName("off")));
  fireEvent.click(view.getByText(t("grill.level.deep")));
  act(() => useComposer.getState().setText(SESSION_ID, "/plan 设计接口"));
  expect(view.getByLabelText(levelName("deep"))).toBeTruthy();
  const editor = await waitFor(() => {
    const node = view.container.querySelector(".cm-content");
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  fireEvent.keyDown(editor, { key: "Enter" });
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("session/prompt", {
      session_id: SESSION_ID,
      input: [{ type: "text", text: "设计接口" }],
      enter_plan: true,
      grill: "deep",
    }),
  );
  expect(call).not.toHaveBeenCalledWith("session/set_grill", expect.anything());
  expect(call).not.toHaveBeenCalledWith("session/plan_mode", expect.anything());
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("");
  expect(view.getByLabelText(levelName("deep"))).toBeTruthy();
  act(() =>
    useTranscript.getState().mutate(SESSION_ID, (current) => {
      applyUpdate(current, { type: "plan_mode_changed", active: true });
      applyUpdate(current, { type: "grill_changed", intensity: "deep" });
    }),
  );
  expect(view.getByLabelText(levelName("deep")).hasAttribute("disabled")).toBe(false);
  await act(async () => prompt.resolve({}));
});

it("Plan 在关闭档且没有决策时仍可调档，提交计划或退出模式后隐藏", () => {
  seedSession(true, "off");
  const view = mount();
  expect(view.getByLabelText(levelName("off"))).toBeTruthy();
  expect(view.queryByText(t("grill.interviewing"))).toBeNull();
  act(() =>
    useTranscript.getState().mutate(SESSION_ID, (current) => {
      applyUpdate(current, {
        type: "plan_submitted",
        plan: {
          plan_id: "p",
          title: "接口",
          path: "local://p.md",
          markdown: "# 接口",
          status: "submitted",
        },
      });
    }),
  );
  expect(view.queryByLabelText(levelName("off"))).toBeNull();
  const toggle = (active: boolean) =>
    act(() =>
      useTranscript.getState().mutate(SESSION_ID, (current) => {
        applyUpdate(current, { type: "plan_mode_changed", active });
      }),
    );
  toggle(false);
  toggle(true);
  expect(view.getByLabelText(levelName("off"))).toBeTruthy();
  toggle(false);
  expect(view.queryByLabelText(levelName("off"))).toBeNull();
});

it("大量决策时仅显示最新短签，早期项折叠到 +N 浮层并支持搜索与展开完整问答", () => {
  seedSession(true, "balanced", makeDecisions(16));
  const { getByLabelText, getByPlaceholderText, getByText, queryByText } = mount();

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
  const info = seedSession(true, "balanced", makeDecisions(2));
  const callSpy = vi.spyOn(rpc, "call").mockResolvedValue({ ...info, grill: "deep" });

  const { getByRole, getByText } = mount();

  fireEvent.click(getByRole("button", { name: levelName("balanced") }));
  fireEvent.click(getByText(t("grill.level.deep")));

  await waitFor(() => {
    expect(callSpy).toHaveBeenCalledWith("session/set_grill", {
      session_id: SESSION_ID,
      intensity: "deep",
    });
  });
});
