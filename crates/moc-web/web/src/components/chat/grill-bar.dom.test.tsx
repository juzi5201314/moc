import { act, cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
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
    expect(call).toHaveBeenCalledWith(
      "session/prompt",
      {
        session_id: SESSION_ID,
        input: [{ type: "text", text: "设计接口" }],
        enter_plan: true,
        grill: "deep",
      },
      false,
    ),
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

it("决策栏优先显示最新回答，浮层支持搜索和展开原问题", () => {
  seedSession(true, "balanced", makeDecisions(16));
  const view = mount();
  expect(view.getByRole("button", { name: /Topic16:\s*Full answer number 16/ })).toBeTruthy();
  expect(view.queryByText("Full question number 16?")).toBeNull();

  fireEvent.click(view.getByLabelText(t("grill.decisions_overflow", { n: 16 })));
  const list = within(view.getByRole("dialog"));
  const search = list.getByPlaceholderText(t("grill.search_placeholder"));
  fireEvent.change(search, { target: { value: "Topic3" } });
  expect(list.getByText("Full answer number 3")).toBeTruthy();
  expect(list.queryByText("Topic16")).toBeNull();
  fireEvent.click(list.getByText("Topic3"));
  expect(list.getByText("Full question number 3?")).toBeTruthy();
  expect(list.getByText("Full answer number 3")).toBeTruthy();
});

it("决策栏和浮层优先展示原答，保留自定义回答与换行，缺少原答时显示短签", () => {
  const answer = "仅允许已确认的目录\n其余目录单独审批";
  seedSession(true, "off", [
    { id: "a", topic: "上下文", value: "接近 Co…", answer: "接近 Codex 的上下文策略" },
    { id: "b", topic: "回退", value: "完整回退" },
    { id: "c", topic: "审批", value: "Custom", answer },
  ]);
  const view = mount();
  const chip = view.getByRole("button", { name: /审批:\s*仅允许已确认的目录/ });
  expect(chip.textContent).toContain(answer);
  fireEvent.click(chip);
  const list = within(view.getByRole("dialog"));
  expect(list.getByText("接近 Codex 的上下文策略")).toBeTruthy();
  expect(list.getByText("完整回退")).toBeTruthy();
  expect(list.getByText(answer, { normalizer: (text) => text })).toBeTruthy();
  expect(list.queryByText("Custom")).toBeNull();
});

it("宽度变化时保留最新回答，空间恢复后显示之前的决策", () => {
  const resize = new Map<Element, () => void>();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      private callback: () => void;
      constructor(callback: () => void) {
        this.callback = callback;
      }
      observe(element: Element) {
        resize.set(element, this.callback);
      }
      unobserve() {}
      disconnect() {}
    },
  );
  seedSession(true, "balanced", makeDecisions(3));
  const view = mount();
  const trigger = view.getByLabelText(t("grill.decisions_overflow", { n: 3 }));
  const track = trigger.parentElement as HTMLElement;
  const sizes = track.firstElementChild as HTMLElement;
  sizes.style.fontSize = "11px";
  track.style.columnGap = "6px";
  for (const [index, child] of Array.from(sizes.children).entries()) {
    vi.spyOn(child, "getBoundingClientRect").mockReturnValue(
      new DOMRect(0, 0, index < 2 ? 50 : 220),
    );
  }
  const setWidth = (width: number) => {
    vi.spyOn(track, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, width));
    act(() => resize.get(track)?.());
  };
  setWidth(300);
  expect(trigger.textContent).toBe("+2");
  expect(view.queryByRole("button", { name: /Topic2:/ })).toBeNull();
  expect(view.getByRole("button", { name: /Topic3:/ })).toBeTruthy();
  setWidth(750);
  expect(trigger.textContent).toBe(t("grill.decisions_count", { n: 3 }));
  expect(view.getAllByRole("button", { name: /Topic\d:/ })).toHaveLength(3);
  setWidth(180);
  expect(trigger.textContent).toBe("+2");
  expect(view.getByRole("button", { name: /Topic3:/ })).toBeTruthy();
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
