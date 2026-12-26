import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import type { ContextUsageResult, ModelInfo, SessionInfo } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { usePrefs } from "@/store/prefs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

const { triggerSessionCompact, refreshContext } = vi.hoisted(() => ({
  triggerSessionCompact: vi.fn(() => Promise.resolve()),
  refreshContext: vi.fn(() => Promise.resolve()),
}));

vi.mock("@/store/lifecycle", () => ({ triggerSessionCompact }));
vi.mock("@/store/transcript", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/store/transcript")>()),
  refreshContext,
}));

import { ContextRing } from "./status-popovers";

const SESSION: SessionInfo = {
  id: "s1",
  title: "Test",
  cwd: "/repo",
  model: "p/m",
  permission: "full",
  autonomy: "default",
  engine: "standard",
  fast_mode: false,
  plan_active: false,
  created_at_ms: 0,
  updated_at_ms: 0,
};

const CONTEXT: ContextUsageResult = {
  context_window: 100_000,
  total_tokens: 80_000,
  sections: [
    { name: "system", tokens: 1_000 },
    { name: "AGENTS.md", tokens: 4_000 },
    { name: "tools", tokens: 5_000 },
    { name: "messages", tokens: 70_000 },
  ],
};

const initialUi = useUi.getState();
const initialConnection = useConnection.getState();
const initialLocale = useI18n.getState().locale;

const MODELS: ModelInfo[] = [
  { id: "p/m", display_name: "p/m", thinking_levels: ["low", "high"] },
  { id: "c/fast", display_name: "c/fast", thinking_levels: ["off", "low", "medium"] },
];

function renderRing(sessionId = "s1", context = CONTEXT) {
  return render(
    <TooltipProvider>
      <ContextRing sessionId={sessionId} context={context} />
    </TooltipProvider>,
  );
}

const scrollIntoView = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "scrollIntoView");

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener() {},
    removeEventListener() {},
  }));
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.defineProperty(HTMLElement.prototype, "scrollIntoView", {
    configurable: true,
    value: vi.fn(),
  });
  useI18n.setState({ locale: "zh" });
  useUi.setState(initialUi);
  useConnection.setState({
    ...initialConnection,
    config: {
      cwd: "/repo",
      default_model: "p/m",
      models: MODELS,
      agents: [],
      recent_models: [],
      pinned_models: [],
      model_levels: { "c/fast": "medium" },
      features: {},
    },
  });
  useTranscript.setState({ bySession: { s1: createView(SESSION) } });
  triggerSessionCompact.mockClear();
  refreshContext.mockClear();
});

afterEach(() => {
  cleanup();
  usePrefs.setState({ contextIndicator: "zones" });
  useUi.setState(initialUi);
  useConnection.setState(initialConnection);
  useI18n.setState({ locale: initialLocale });
  useTranscript.setState({ bySession: {} });
  if (scrollIntoView)
    Object.defineProperty(HTMLElement.prototype, "scrollIntoView", scrollIntoView);
  else delete (HTMLElement.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  vi.unstubAllGlobals();
});

it.each([
  [true, 85_000, 85, "85%", "距自动压缩 5K · 阈值 85%"],
  [true, 75_000, 75, "75%", "已达自动压缩阈值 · 75%"],
  [true, 120_000, 100, null, "距自动压缩 40K · 阈值 120%"],
  [false, 85_000, null, null, "自动压缩已关闭"],
] as const)(
  "根据会话策略绘制刻度、斜纹保留区并显示距压缩余量：%s / %s",
  (autoEnabled, threshold, tickPosition, zoneLeft, label) => {
    // 径向刻度属于 classic 样式；浮层占用条在阈值小于 100% 时铺斜纹保留区。
    usePrefs.setState({ contextIndicator: "classic" });
    const ui = renderRing("s1", {
      ...CONTEXT,
      compaction: { auto_enabled: autoEnabled, threshold_tokens: threshold },
    });
    const trigger = ui.getByRole("button", { name: "Context 80%" });
    const tick = trigger.querySelector("svg line");
    expect(tick?.getAttribute("transform") ?? null).toBe(
      tickPosition === null ? null : `rotate(${tickPosition * 3.6} 9 9)`,
    );
    fireEvent.focus(trigger);
    expect(ui.getByRole("tooltip").textContent).toContain(label);
    fireEvent.click(trigger);
    const popover = ui.getByRole("dialog");
    expect(popover.textContent).toContain(label);
    const zone = popover.querySelector<HTMLElement>('[data-slot="context-threshold-zone"]');
    expect(zone?.style.left ?? null).toBe(zoneLeft);
  },
);

it("展示 Messages 与 Overhead 分组（含子项占比），点击 Compact… 原地切确认态", async () => {
  const ui = renderRing();
  fireEvent.click(ui.getByRole("button", { name: "Context 80%" }));
  const popover = ui.getByRole("dialog");
  expect(popover.textContent).not.toContain("自动压缩");
  expect(popover.textContent).not.toContain("Free space");

  // 验证分组顺序（Overhead 子项按 token 降序）且子项同时展示 token 与占比。
  const rows = [...popover.querySelectorAll("li")].map((li) => li.textContent);
  expect(rows).toEqual([
    "Messages70K70.0%",
    "Overhead10K10.0%",
    "tools5K5.0%",
    "AGENTS.md4K4.0%",
    "system1K1.0%",
  ]);

  // 点击底部 Compact… 不直接发起 RPC，而是原地切换到确认视图。
  fireEvent.click(ui.getByRole("button", { name: "Compact…" }));
  expect(triggerSessionCompact).not.toHaveBeenCalled();
  expect(ui.getByText("Compact context")).toBeTruthy();

  // 取消回到总览态，不关闭浮层。
  fireEvent.click(ui.getByRole("button", { name: "Cancel" }));
  expect(ui.getByRole("button", { name: "Details" })).toBeTruthy();
  expect(triggerSessionCompact).not.toHaveBeenCalled();

  // 再次进入确认态、在只读模型选择器中指定独立压缩模型后确认。
  fireEvent.click(ui.getByRole("button", { name: "Compact…" }));
  const modelTrigger = ui.getByRole("button", { name: "压缩模型" });
  expect(modelTrigger.textContent).toContain("Current model (m)");
  fireEvent.click(modelTrigger);
  fireEvent.click(await ui.findByText("fast"));
  expect(modelTrigger.textContent).toContain("fast · medium");
  fireEvent.click(ui.getByRole("button", { name: "Compact" }));

  expect(triggerSessionCompact).toHaveBeenCalledTimes(1);
  expect(triggerSessionCompact).toHaveBeenCalledWith("s1", "c/fast:medium");
  await waitFor(() => expect(ui.queryByText("Compact context")).toBeNull());
});

it("运行中、只读与压缩中时禁用 Compact 入口", () => {
  const view = createView(SESSION);
  view.running = true;
  useTranscript.setState({ bySession: { s1: view } });

  const ui = renderRing();
  fireEvent.click(ui.getByRole("button", { name: "Context 80%" }));
  expect(ui.getByRole("button", { name: "Compact…" }).hasAttribute("disabled")).toBe(true);

  const readOnlyView = createView(SESSION);
  readOnlyView.readOnly = true;
  act(() => {
    useTranscript.setState({ bySession: { s1: readOnlyView } });
  });
  expect(ui.getByRole("button", { name: "Compact…" }).hasAttribute("disabled")).toBe(true);

  act(() => {
    useTranscript.setState({ bySession: { s1: createView(SESSION) } });
    useUi.setState({ compactingSessions: { s1: true } });
  });
  expect(ui.getByRole("button", { name: "Compacting…" }).hasAttribute("disabled")).toBe(true);
});
