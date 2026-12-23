import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createView } from "@/lib/transcript-model";
import type { AgentInfo, SessionInfo } from "@/protocol/types";
import { useTranscript } from "@/store/transcript";
import { HeaderTooltip, SubagentFocusHeader } from "./session-header";

const LONG_MODEL =
  "openrouter/enterprise-custom-gateway-us-east/deepseek-v4.1-flash-1214-flex-extended-context-preview-20261221:max";
const LONG_PRESET = "swarm-verify-integration-runner";
const LONG_ROOT_TITLE = "RimWorld Mod Compatibility Audit and Automated Patch Verification";
const LONG_AGENT_TITLE = "verify-mod-loader-xml-patch-ordering-and-runtime-hooks";

const ROOT_SESSION: SessionInfo = {
  id: "ses-root",
  title: LONG_ROOT_TITLE,
  model: LONG_MODEL,
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/home/dev/projects/webmc-rimworld-workspace",
  created_at_ms: 1000,
  updated_at_ms: 2000,
};

function makeAgent(id: string, title: string, status: AgentInfo["status"]): AgentInfo {
  return {
    id,
    parent_id: ROOT_SESSION.id,
    title,
    model: LONG_MODEL,
    cwd: ROOT_SESSION.cwd,
    preset: LONG_PRESET,
    status,
    created_at_ms: 1000,
    updated_at_ms: 2000,
    last_message: "",
  };
}

function seedSwarmSubagents() {
  const rootView = createView(ROOT_SESSION);
  rootView.swarm = {
    swarm_id: "sw-1",
    root_id: ROOT_SESSION.id,
    title: "Verify RimWorld mods",
    phase: "running",
    paused: false,
    automatic: true,
    head: 42,
    revision: 1,
    version: 1,
    pulse: { members: 11, working: 2, queued: 0, interrupted: 0 },
  };
  rootView.agents = {
    "ag-1": makeAgent("ag-1", LONG_AGENT_TITLE, "running"),
    "ag-2": makeAgent("ag-2", "verify-secondary-worker", "completed"),
  };
  const childView = createView({
    ...ROOT_SESSION,
    id: "ag-1",
    parent_session_id: ROOT_SESSION.id,
    title: LONG_AGENT_TITLE,
  });
  useTranscript.setState({
    bySession: {
      [ROOT_SESSION.id]: rootView,
      "ag-1": childView,
    },
  });
}

beforeEach(() => {
  vi.stubGlobal(
    "matchMedia",
    vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  seedSwarmSubagents();
});

afterEach(() => {
  cleanup();
  useTranscript.setState({ bySession: {} });
  vi.unstubAllGlobals();
});

it("蜂群子代理顶栏对超长模型 ID 与元信息按容器查询限宽截断，并通过 Tooltip 展示完整内容", async () => {
  const ui = render(
    <TooltipProvider delayDuration={0}>
      <SubagentFocusHeader rootSessionId={ROOT_SESSION.id} stack={["ag-1"]} />
    </TooltipProvider>,
  );

  // 模型名按容器查询显隐、限制最大宽度且允许收缩，不再用 viewport 断点 + shrink-0 挤爆顶栏。
  const shortModel = LONG_MODEL.slice(LONG_MODEL.indexOf("/") + 1);
  const modelEl = ui.getByText(shortModel);
  expect(modelEl.className).toContain("truncate");
  expect(modelEl.className).toContain("max-w-[9rem]");
  expect(modelEl.className).toContain("@min-[50rem]/session:inline-block");
  expect(modelEl.className).not.toContain("shrink-0");
  expect(modelEl.className).not.toContain("xl:inline");

  // 预设徽标同样限宽截断并走容器查询，绝不写死 shrink-0。
  const presetEl = ui.getByText(LONG_PRESET);
  expect(presetEl.className).toContain("truncate");
  expect(presetEl.className).toContain("max-w-[7rem]");
  expect(presetEl.className).toContain("@min-[44rem]/session:inline-block");
  expect(presetEl.className).not.toContain("shrink-0");

  // 悬停在模型名上时，Tooltip 展示完整原始模型 ID（含 provider 前缀）。
  fireEvent.pointerMove(modelEl);
  fireEvent.mouseEnter(modelEl);
  await waitFor(() => {
    const tooltip = ui.getByRole("tooltip");
    expect(tooltip.textContent).toContain(LONG_MODEL);
  });

  fireEvent.pointerLeave(modelEl);
  fireEvent.mouseLeave(modelEl);

  // 悬停在当前子代理按钮上时，Tooltip 汇总完整标题、状态、预设与完整模型 ID，窄屏隐藏徽标也不丢信息。
  const siblingTrigger = ui.getByRole("button", { name: new RegExp(LONG_AGENT_TITLE) });
  fireEvent.focus(siblingTrigger);
  await waitFor(() => {
    const tooltip = ui.getByRole("tooltip");
    expect(tooltip.textContent).toContain(LONG_AGENT_TITLE);
    expect(tooltip.textContent).toContain(LONG_PRESET);
    expect(tooltip.textContent).toContain(LONG_MODEL);
  });

  // 打开同级切换 Popover 后 Tooltip 立即收起，不遮挡列表，且不会自动触发首项 Tooltip。
  fireEvent.click(siblingTrigger);
  await waitFor(() => {
    expect(ui.queryByRole("tooltip")).toBeNull();
    expect(ui.getByText("verify-secondary-worker")).toBeTruthy();
  });

  // 悬停在兄弟列表项时展示完整标题、预设与模型 ID；列表内 preset 自身也有限宽截断。
  const secondItem = ui.getByText("verify-secondary-worker").closest("button");
  expect(secondItem).toBeTruthy();
  const itemPreset = secondItem?.querySelector("span.truncate.rounded-md");
  expect(itemPreset?.className).toContain("max-w-[6.5rem]");
  if (secondItem) {
    fireEvent.pointerMove(secondItem);
    fireEvent.mouseEnter(secondItem);
  }
  await waitFor(() => {
    const tooltip = ui.getByRole("tooltip");
    expect(tooltip.textContent).toContain("verify-secondary-worker");
    expect(tooltip.textContent).toContain(LONG_MODEL);
  });
});

it("未挂载 TooltipProvider 时 HeaderTooltip 安全降级直接渲染子元素", () => {
  const ui = render(
    <HeaderTooltip content={LONG_MODEL}>
      <span>short-model</span>
    </HeaderTooltip>,
  );
  expect(ui.getByText("short-model")).toBeTruthy();
  expect(ui.queryByRole("tooltip")).toBeNull();
});

it("蜂群顶栏胶囊在空闲、完成与存在中断成员时展示准确状态文案", () => {
  const setSwarmState = (
    phase: "running" | "complete",
    pulse: { members: number; working: number; queued: number; interrupted: number },
  ) => {
    const rootView = createView(ROOT_SESSION);
    rootView.swarm = {
      swarm_id: "sw-1",
      root_id: ROOT_SESSION.id,
      title: "Verify RimWorld mods",
      phase,
      paused: false,
      automatic: true,
      head: 42,
      revision: 1,
      version: 1,
      pulse,
    };
    rootView.agents = {
      "ag-1": makeAgent("ag-1", LONG_AGENT_TITLE, "failed"),
    };
    useTranscript.setState({
      bySession: {
        [ROOT_SESSION.id]: rootView,
        "ag-1": createView({
          ...ROOT_SESSION,
          id: "ag-1",
          parent_session_id: ROOT_SESSION.id,
          title: LONG_AGENT_TITLE,
        }),
      },
    });
  };

  setSwarmState("running", { members: 14, working: 0, queued: 0, interrupted: 0 });
  const ui = render(
    <TooltipProvider delayDuration={0}>
      <SubagentFocusHeader rootSessionId={ROOT_SESSION.id} stack={["ag-1"]} />
    </TooltipProvider>,
  );
  expect(ui.getByRole("button", { name: /Swarm · Waiting/ })).toBeTruthy();
  expect(ui.queryByText(/0\/14 working/)).toBeNull();

  cleanup();
  setSwarmState("complete", { members: 14, working: 0, queued: 0, interrupted: 0 });
  const doneUi = render(
    <TooltipProvider delayDuration={0}>
      <SubagentFocusHeader rootSessionId={ROOT_SESSION.id} stack={["ag-1"]} />
    </TooltipProvider>,
  );
  expect(doneUi.getByRole("button", { name: /Swarm · Done/ })).toBeTruthy();
  expect(doneUi.queryByText(/Accepted · resting/)).toBeNull();

  cleanup();
  setSwarmState("complete", { members: 14, working: 0, queued: 0, interrupted: 1 });
  const warnUi = render(
    <TooltipProvider delayDuration={0}>
      <SubagentFocusHeader rootSessionId={ROOT_SESSION.id} stack={["ag-1"]} />
    </TooltipProvider>,
  );
  expect(warnUi.getByRole("button", { name: /Swarm · 1 interrupted/ })).toBeTruthy();
});
