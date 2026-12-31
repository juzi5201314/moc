import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { SessionInfo } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { usePanel } from "@/store/panel";
import { useSubscriptions } from "@/store/subscriptions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useWorktrees } from "@/store/worktrees";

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
  AppFrame: ({
    main,
    rightbar,
    rightbarOpen,
  }: {
    main: ReactNode;
    rightbar: ReactNode;
    rightbarOpen?: boolean;
  }) => (
    <div data-testid="mock-app-frame" data-rightbar-open={String(Boolean(rightbarOpen))}>
      {main}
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
  ChatThread: ({ sessionId }: { sessionId: string }) => (
    <div data-testid="mock-chat-thread">{sessionId}</div>
  ),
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

describe("App 会话工作区", () => {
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
    useTranscript.setState({ bySession: {} });
    useSubscriptions.setState({ syncing: {} });
    useConnection.setState({ status: "offline" });
    useWorktrees.setState({ overview: null });
  });

  it("首条消息准备失败时显示恢复操作，已合并后可一键安全释放", async () => {
    const wt = {
      id: "wt_01",
      repo_root: "/repo",
      path: "/wt",
      branch: "moc/01",
      base_branch: "main",
      managed: true,
    };
    const session: SessionInfo = {
      id: sessionId,
      title: "工作树",
      cwd: wt.path,
      model: "test",
      engine: "standard",
      engine_locked: false,
      permission: "workspace",
      autonomy: "default",
      plan_active: false,
      grill: "off",
      created_at_ms: 0,
      updated_at_ms: 0,
      worktree: { ...wt, status: "prepare_failed", prepare_error: "setup error" },
    };
    useTranscript.setState({ bySession: { [sessionId]: createView(session) } });
    render(<App />);
    expect(screen.getByText(t("wt.prepare_failed_title"))).toBeTruthy();
    expect(screen.getByText(t("wt.ignore_continue"))).toBeTruthy();
    expect(screen.getByText(t("wt.rollback_delete"))).toBeTruthy();
    vi.mocked(rpc.call).mockResolvedValueOnce({
      session: { ...session, worktree: { ...wt, status: "active" } },
    });
    await act(async () => {
      fireEvent.click(screen.getByText(t("common.retry")));
    });
    expect(rpc.call).toHaveBeenCalledWith("workspace/worktree_prepare_action", {
      session_id: sessionId,
      action: "retry",
    });
    act(() => {
      useConnection.setState({ status: "online" });
      useWorktrees.setState({
        overview: {
          warnings: {
            total_disk_bytes: 4096,
            disk_limit_bytes: 8192,
            disk_exceeded: false,
            repo_count: 1,
            repo_limit: 5,
            repo_count_exceeded: false,
            orphan_count: 0,
            cleanable_count: 0,
          },
          worktrees: [
            {
              ...wt,
              created_at_ms: 0,
              last_active_ms: 0,
              exists: true,
              locked: true,
              orphan: false,
              merged: true,
              auto_gc: true,
              auto_clean_eligible: false,
              can_release: true,
              disk_bytes: 4096,
              ahead: 0,
              behind: 0,
              status: { staged: 0, unstaged: 0, conflicted: 0, untracked: 0 },
            },
          ],
        },
      });
    });
    vi.mocked(rpc.call).mockResolvedValueOnce({
      session: { ...session, worktree: { ...wt, status: "cleaned" } },
      removed_dir: true,
    });
    await act(async () => {
      fireEvent.click(screen.getByText(t("wt.release_now")));
    });
    expect(rpc.call).toHaveBeenCalledWith("workspace/worktree_clean", {
      session_id: sessionId,
      force: false,
      delete_unmerged_branch: false,
      preserve_branch: false,
    });
    expect(screen.getByText(t("wt.recreate"))).toBeTruthy();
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

  it("切入尚未就绪的新会话时 150ms 内保留上一会话主舞台，就绪即直切、超时再显加载态", () => {
    const makeSession = (id: string): SessionInfo => ({
      id,
      title: id,
      cwd: "/repo",
      model: "test",
      engine: "standard",
      engine_locked: false,
      permission: "workspace",
      autonomy: "default",
      plan_active: false,
      grill: "off",
      created_at_ms: 0,
      updated_at_ms: 0,
    });
    const viewA = createView(makeSession("ses-a"));
    viewA.blocks = [{ kind: "user", id: "u-a", text: "你好", images: [], atMs: 1 }];
    const viewB = createView(makeSession("ses-b"));
    viewB.blocks = [{ kind: "user", id: "u-b", text: "新会话", images: [], atMs: 2 }];

    useConnection.setState({ status: "online" });
    useTabs.setState({ active: "ses-a" });
    useTranscript.setState({ bySession: { "ses-a": viewA } });

    const { container } = render(<App />);
    expect(screen.getByTestId("mock-chat-thread").textContent).toBe("ses-a");

    // 切到尚未加载的 ses-b：150ms 内继续展示 ses-a，不闪白屏也不卸载主舞台。
    act(() => {
      useSubscriptions.setState({ syncing: { "ses-b": true } });
      useTabs.setState({ active: "ses-b" });
    });
    expect(screen.getByTestId("mock-chat-thread").textContent).toBe("ses-a");
    expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
    expect(container.querySelector(".animate-spin")).toBeNull();

    // 100ms 时快照到达：直接一帧切到 ses-b。
    act(() => {
      vi.advanceTimersByTime(100);
      useTranscript.setState({ bySession: { "ses-a": viewA, "ses-b": viewB } });
      useSubscriptions.setState({ syncing: {} });
    });
    expect(screen.getByTestId("mock-chat-thread").textContent).toBe("ses-b");
    expect(container.querySelector('[aria-busy="true"]')).toBeNull();

    // 切到慢加载的 ses-c：超过 150ms 后切入加载态并立即展示 spinner。
    act(() => {
      useSubscriptions.setState({ syncing: { "ses-c": true } });
      useTabs.setState({ active: "ses-c" });
    });
    expect(screen.getByTestId("mock-chat-thread").textContent).toBe("ses-b");
    act(() => {
      vi.advanceTimersByTime(150);
    });
    expect(screen.queryByTestId("mock-chat-thread")).toBeNull();
    expect(container.querySelector(".animate-spin")).not.toBeNull();
  });
});
