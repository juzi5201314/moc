import { act, cleanup, render } from "@testing-library/react";
import { Profiler } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createView } from "@/lib/transcript-model";
import type { AgentInfo, SessionInfo, SessionUpdate } from "@/protocol/types";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";

const handlers = vi.hoisted(() => new Map<string, Set<(params: unknown) => void>>());

vi.mock("@/protocol/client", () => ({
  rpc: {
    connect: vi.fn(),
    dispose: vi.fn(),
    call: vi.fn(async () => ({})),
    on: (name: string, handler: (params: unknown) => void) => {
      let set = handlers.get(name);
      if (!set) {
        set = new Set();
        handlers.set(name, set);
      }
      set.add(handler);
      return () => {
        set.delete(handler);
      };
    },
    onRequest: vi.fn(),
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

// 在 App 隔离渲染测试中将重型业务子组件替换为轻量占位，专注验证根 App 与顶层宿主自身不因流式增量重渲染。
vi.mock("@/components/chat/chat-thread", () => ({
  ChatThread: () => <div data-testid="mock-chat-thread" />,
}));
vi.mock("@/components/chat/composer-bar", () => ({
  ComposerBar: () => <div data-testid="mock-composer-bar" />,
}));
vi.mock("@/components/panels/inspector-panel", () => ({
  InspectorPanel: () => <div data-testid="mock-inspector" />,
}));
vi.mock("@/components/panels/subagent-composer", () => ({
  SubagentComposer: () => null,
}));
vi.mock("@/components/chat/browser-waiting-bar", () => ({
  BrowserWaitingBar: () => null,
}));
vi.mock("@/components/chat/welcome", () => ({
  WelcomeView: () => <div data-testid="mock-welcome" />,
}));
vi.mock("@/components/sketch/sketch-host", () => ({
  SketchModalHost: () => null,
}));
vi.mock("@/components/dialogs/delete-session-dialog", () => ({
  DeleteSessionDialog: () => null,
}));
vi.mock("@/components/dialogs/delete-workspace-dialog", () => ({
  DeleteWorkspaceDialog: () => null,
}));

import { App } from "@/App";
import { AddContextMenu } from "@/components/chat/add-context-menu";
import { ComposerStatus } from "@/components/chat/composer-parts";
import { OverviewPanel } from "@/components/chat/overview-panel";
import { SessionHeader, SubagentFocusHeader } from "@/components/chat/session-header";
import { AgentTabView } from "@/components/panels/agent-panel";
import { WorkspaceFoldedBadge } from "@/components/sidebar/workspace-sidebar";
import { rpc } from "@/protocol/client";
import { resetSubscriptionsForTest } from "@/store/subscriptions";
import { flushDeltas } from "@/store/transcript";

const ROOT_SESSION: SessionInfo = {
  id: "ses-stream",
  title: "Streaming Isolation Session",
  model: "claude-sonnet-4",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/workspace/demo",
  created_at_ms: 1000,
  updated_at_ms: 2000,
};

const CHILD_SESSION: SessionInfo = {
  ...ROOT_SESSION,
  id: "ag-child",
  parent_session_id: ROOT_SESSION.id,
  title: "Child Worker",
};

const CHILD_AGENT: AgentInfo = {
  id: CHILD_SESSION.id,
  parent_id: ROOT_SESSION.id,
  title: CHILD_SESSION.title,
  model: ROOT_SESSION.model,
  cwd: ROOT_SESSION.cwd,
  preset: "worker",
  status: "running",
  created_at_ms: 1000,
  updated_at_ms: 2000,
  last_message: "",
};

const seqBySession = new Map<string, number>();

function emitUpdate(sessionId: string, update: SessionUpdate): void {
  const listeners = handlers.get("session/update");
  if (!listeners || listeners.size === 0) throw new Error("missing session/update handler");
  const nextSeq = (seqBySession.get(sessionId) ?? 0) + 1;
  seqBySession.set(sessionId, nextSeq);
  const payload = {
    session_id: sessionId,
    subscription_id: `sub-${sessionId}`,
    epoch: 1,
    seq: nextSeq,
    update,
  };
  for (const listener of listeners) listener(payload);
}

function seedRunningSession(): void {
  const rootView = createView(ROOT_SESSION);
  rootView.running = true;
  rootView.agents = { [CHILD_AGENT.id]: CHILD_AGENT };
  rootView.blocks = [
    {
      kind: "user",
      id: "u-1",
      text: "hello",
      images: [],
      atMs: 1000,
    },
  ];
  rootView.live = {
    promptId: "p-1",
    model: ROOT_SESSION.model,
    startedAt: 1000,
    generationBlockIds: [],
    batchOf: {},
  };

  const childView = createView(CHILD_SESSION);
  childView.running = true;
  childView.live = {
    promptId: "p-child",
    model: CHILD_SESSION.model,
    startedAt: 1000,
    generationBlockIds: [],
    batchOf: {},
  };

  useTranscript.setState({
    bySession: {
      [ROOT_SESSION.id]: rootView,
      [CHILD_SESSION.id]: childView,
    },
    activity: { [ROOT_SESSION.id]: { running: true } },
    permissions: {},
    asks: {},
  });
  useSessions.setState({
    list: [ROOT_SESSION],
    extra: {},
    statuses: {},
  });
  useTabs.setState({ active: ROOT_SESSION.id, open: [ROOT_SESSION.id] });
  useUi.setState({ overviewOpen: false, focusedAgents: {} });
}

function dispatchStreamingFlushes(count = 60): void {
  for (let i = 0; i < count; i++) {
    act(() => {
      emitUpdate(ROOT_SESSION.id, {
        type: "assistant_delta",
        prompt_id: "p-1",
        delta:
          i % 5 === 0 ? { type: "reasoning", delta: `r${i}` } : { type: "text", delta: `t${i}` },
      });
      emitUpdate(CHILD_SESSION.id, {
        type: "assistant_delta",
        prompt_id: "p-child",
        delta: { type: "text", delta: `c${i}` },
      });
      flushDeltas();
    });
  }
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
  vi.mocked(rpc.call).mockResolvedValue({} as never);
  seqBySession.clear();
  resetSubscriptionsForTest();
  seedRunningSession();
});

afterEach(() => {
  cleanup();
  useTranscript.setState({ bySession: {}, activity: {}, permissions: {}, asks: {} });
  useUi.setState({ overviewOpen: false, focusedAgents: {} });
  vi.unstubAllGlobals();
});

describe("流式切片与元数据切片渲染隔离", () => {
  it("60 次文本与思考增量冲刷期间 App 与各 chrome 组件零重渲染", async () => {
    const counts = {
      app: 0,
      foldedBadge: 0,
      sessionHeader: 0,
      subagentHeader: 0,
      agentTabView: 0,
      composerStatus: 0,
      overviewPanel: 0,
      addContextMenu: 0,
    };

    const countOf = (key: keyof typeof counts) => () => {
      counts[key]++;
    };

    render(
      <TooltipProvider delayDuration={0}>
        <Profiler id="app" onRender={countOf("app")}>
          <App />
        </Profiler>
        <Profiler id="foldedBadge" onRender={countOf("foldedBadge")}>
          <WorkspaceFoldedBadge sessions={[ROOT_SESSION]} active={ROOT_SESSION.id} />
        </Profiler>
        <Profiler id="sessionHeader" onRender={countOf("sessionHeader")}>
          <SessionHeader sessionId={ROOT_SESSION.id} />
        </Profiler>
        <Profiler id="subagentHeader" onRender={countOf("subagentHeader")}>
          <SubagentFocusHeader rootSessionId={ROOT_SESSION.id} stack={[CHILD_SESSION.id]} />
        </Profiler>
        <Profiler id="agentTabView" onRender={countOf("agentTabView")}>
          <AgentTabView sessionId={ROOT_SESSION.id} agentId={CHILD_SESSION.id} />
        </Profiler>
        <Profiler id="composerStatus" onRender={countOf("composerStatus")}>
          <ComposerStatus sessionId={ROOT_SESSION.id} todos={[]} />
        </Profiler>
        <Profiler id="overviewPanel" onRender={countOf("overviewPanel")}>
          <OverviewPanel sessionId={ROOT_SESSION.id} />
        </Profiler>
        <Profiler id="addContextMenu" onRender={countOf("addContextMenu")}>
          <AddContextMenu
            disabled={false}
            canCommand
            canSkill
            sessionId={ROOT_SESSION.id}
            onUpload={vi.fn()}
            onBrowseServer={vi.fn()}
            onInsert={vi.fn()}
            onInsertRef={vi.fn()}
            onClose={vi.fn()}
          />
        </Profiler>
      </TooltipProvider>,
    );

    await act(async () => {
      await Promise.resolve();
    });

    const baseline = { ...counts };
    dispatchStreamingFlushes(60);

    expect(counts).toEqual(baseline);
    const rootBlocks = useTranscript.getState().streamBySession[ROOT_SESSION.id]?.blocks ?? [];
    expect(rootBlocks.length).toBeGreaterThan(1);
    expect(rootBlocks.some((b) => b.kind === "text" && b.text.includes("t59"))).toBe(true);
    expect(rootBlocks.some((b) => b.kind === "reasoning" && b.text.includes("r55"))).toBe(true);
  });

  it("元数据变更（标题重命名、新计划、新 diff、运行态切换）仍立即刷新订阅组件", async () => {
    const ui = render(
      <TooltipProvider delayDuration={0}>
        <WorkspaceFoldedBadge sessions={[ROOT_SESSION]} active={ROOT_SESSION.id} />
        <SessionHeader sessionId={ROOT_SESSION.id} />
        <ComposerStatus sessionId={ROOT_SESSION.id} todos={[]} />
      </TooltipProvider>,
    );

    await act(async () => {
      await Promise.resolve();
    });

    expect(ui.getByText("Streaming Isolation Session")).toBeTruthy();

    // 标题重命名
    act(() => {
      emitUpdate(ROOT_SESSION.id, { type: "title_changed", title: "Renamed Live Title" });
    });
    expect(ui.getByText("Renamed Live Title")).toBeTruthy();

    // 新 diff 更新 ComposerStatus 文件改动计数
    act(() => {
      emitUpdate(ROOT_SESSION.id, {
        type: "tool_finished",
        prompt_id: "p-1",
        tool_call_id: "edit-1",
        name: "edit",
        arguments: "{}",
        status: "completed",
        result: { tool_call_id: "edit-1", content: "ok", is_error: false, images: [] },
        diff: {
          truncated: false,
          files: [
            {
              path: "src/main.ts",
              hunks: [
                {
                  old_start: 1,
                  new_start: 1,
                  lines: [
                    { kind: "delete", text: "old" },
                    { kind: "insert", text: "new" },
                  ],
                },
              ],
            },
          ],
        },
        duration_ms: 8,
      });
    });
    expect(ui.getByText(/1 files changed/i)).toBeTruthy();
    expect(ui.getByText("+1")).toBeTruthy();

    // 新计划提交更新折叠徽标与 metaBySession
    act(() => {
      emitUpdate(ROOT_SESSION.id, {
        type: "plan_submitted",
        plan: {
          plan_id: "plan-1",
          title: "Plan A",
          path: "plan-a.md",
          markdown: "# Plan A",
          version: 1,
          status: "submitted",
        },
      });
    });
    expect(useTranscript.getState().metaBySession[ROOT_SESSION.id]?.plans).toHaveLength(1);

    // 运行态结束
    act(() => {
      emitUpdate(ROOT_SESSION.id, {
        type: "prompt_finished",
        prompt_id: "p-1",
        message: { role: "Assistant", content: [{ Text: "done" }] },
        finish_reason: "Stop",
        usage: { input_tokens: 1, output_tokens: 1 },
      });
    });
    expect(useTranscript.getState().metaBySession[ROOT_SESSION.id]?.running).toBe(false);
  });
});
