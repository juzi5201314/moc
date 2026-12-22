import { act, cleanup, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { usePanel } from "@/store/panel";
import { useTabs } from "@/store/tabs";

const inspectorRenderSpy = vi.fn();

vi.mock("@/protocol/client", () => ({
  rpc: {
    connect: vi.fn(),
    dispose: vi.fn(),
    call: vi.fn(async () => ({})),
    on: vi.fn(() => () => undefined),
    onRequest: vi.fn(),
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

vi.mock("@/components/layout/AppFrame", () => ({
  AppFrame: ({ rightbar, rightbarOpen }: { rightbar: ReactNode; rightbarOpen?: boolean }) => (
    <div data-testid="mock-app-frame" data-rightbar-open={String(Boolean(rightbarOpen))}>
      {rightbar}
    </div>
  ),
}));

vi.mock("@/components/panels/inspector-panel", () => ({
  InspectorPanel: ({ sessionId }: { sessionId: string }) => {
    inspectorRenderSpy(sessionId);
    return <div data-testid="lazy-inspector-panel">{sessionId}</div>;
  },
}));

vi.mock("@/components/sidebar/workspace-sidebar", () => ({
  WorkspaceSidebar: () => null,
}));
vi.mock("@/components/chat/welcome", () => ({
  WelcomeView: () => null,
}));
vi.mock("@/components/chat/chat-thread", () => ({
  ChatThread: () => null,
}));
vi.mock("@/components/chat/composer-bar", () => ({
  ComposerBar: () => null,
}));
vi.mock("@/components/chat/browser-waiting-bar", () => ({
  BrowserWaitingBar: () => null,
}));
vi.mock("@/components/chat/session-header", () => ({
  SessionHeader: () => null,
  SubagentFocusHeader: () => null,
}));
vi.mock("@/components/panels/subagent-composer", () => ({
  SubagentComposer: () => null,
}));
vi.mock("@/components/dialogs/delete-session-dialog", () => ({
  DeleteSessionDialog: () => null,
}));
vi.mock("@/components/dialogs/delete-workspace-dialog", () => ({
  DeleteWorkspaceDialog: () => null,
}));
vi.mock("@/components/sketch/sketch-host", () => ({
  SketchModalHost: () => null,
}));

import { App } from "@/App";

describe("App InspectorPanel 懒加载挂载", () => {
  const sessionId = "ses-lazy-inspector";

  beforeEach(() => {
    vi.useFakeTimers();
    vi.stubGlobal("matchMedia", () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
      addListener() {},
      removeListener() {},
    }));
    inspectorRenderSpy.mockClear();
    useTabs.setState({ active: sessionId });
    usePanel.setState({ bySession: {} });
  });

  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    vi.useRealTimers();
    usePanel.setState({ bySession: {} });
    useTabs.setState({ active: null });
  });

  it("panelOpen 为 false 时不挂载 InspectorPanel，打开后懒加载挂载，关闭后保留退场动画窗口再卸载", async () => {
    render(<App />);

    expect(screen.queryByTestId("lazy-inspector-panel")).toBeNull();
    expect(inspectorRenderSpy).not.toHaveBeenCalled();

    await act(async () => {
      usePanel.getState().setOpen(sessionId, true);
      await Promise.resolve();
    });

    expect(screen.getByTestId("lazy-inspector-panel").textContent).toBe(sessionId);
    expect(inspectorRenderSpy).toHaveBeenCalledWith(sessionId);

    act(() => {
      usePanel.getState().setOpen(sessionId, false);
    });

    // 关闭后 250ms 内保留挂载，确保 AppFrame 的 170ms 退场动效完整播放。
    act(() => {
      vi.advanceTimersByTime(170);
    });
    expect(screen.getByTestId("lazy-inspector-panel")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(80);
    });
    expect(screen.queryByTestId("lazy-inspector-panel")).toBeNull();
  });
});
