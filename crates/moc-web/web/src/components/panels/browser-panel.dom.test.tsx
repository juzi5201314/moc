import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { BrowserStateSnapshot } from "@/protocol/types";
import { useBrowser } from "@/store/browser";
import { BrowserPanel } from "./browser-panel";

vi.mock("./inspector-tabs", () => ({ PanelEmpty: () => null }));
vi.mock("./use-browser-stream", () => {
  const stream = { canvasRef: { current: null }, connected: true, hasFrame: false, send: vi.fn() };
  return { useBrowserStream: () => stream };
});

const idle: BrowserStateSnapshot = {
  session_id: "test",
  active: true,
  control_mode: "agent",
  cursor_state: "idle",
  headless: true,
  tab_count: 1,
  title: "Test",
  url: "about:blank",
  viewport_width: 1280,
  viewport_height: 800,
};

afterEach(() => {
  cleanup();
  useBrowser.setState({ bySession: {} });
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("空闲时可以直接操作或从菜单锁定手动控制，AI 操作时不依赖首帧即可接管或停止", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const human = { ...idle, control_mode: "human" } as const;
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ state: human });
  const show = (state: BrowserStateSnapshot) => {
    act(() => useBrowser.getState().applyState("test", state, false));
  };
  const button = (name: string) => screen.getByRole("button", { name });
  const expectAction = (action: string) => {
    expect(call).toHaveBeenLastCalledWith("browser/control", { session_id: "test", action });
  };
  show(idle);
  render(
    <TooltipProvider>
      <BrowserPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect(screen.queryByRole("button", { name: "Take over" })).toBeNull();
  expect(screen.getByLabelText("Page input").hasAttribute("disabled")).toBe(false);
  fireEvent.pointerDown(button("More"), { button: 0, ctrlKey: false });
  fireEvent.click(await screen.findByRole("menuitem", { name: t("br.keep_manual") }));
  expectAction("takeover");
  call.mockResolvedValueOnce({ state: idle });
  fireEvent.click(await screen.findByRole("button", { name: "Return to AI" }));
  expectAction("release");
  await screen.findByText("Idle");

  const busy = { ...idle, agent_busy: true };
  show(busy);
  expect(screen.getByLabelText("Page input").hasAttribute("disabled")).toBe(true);
  expect(button("Take over").parentElement).toBe(button("Stop").parentElement);
  fireEvent.click(button("Take over"));
  expectAction("takeover");
  await screen.findByText("In control");
  expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();

  show({ ...busy, load_error: { code: "ERR_FAILED", message: "加载失败", url: idle.url } });
  fireEvent.click(button("Stop"));
  expectAction("stop_agent");
  await screen.findByText("In control");
  show({ ...busy, control_mode: "waiting_for_user", pause_reason: "请先登录" });
  expect(screen.getByText("请先登录")).toBeTruthy();
  expect(button("Resume AI")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Take over" })).toBeNull();
});
