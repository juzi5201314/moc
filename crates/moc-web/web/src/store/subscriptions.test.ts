import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  PendingInteraction,
  SessionAttachResult,
  SessionInfo,
  SessionStatusSummary,
  SessionSubscriptionLaggedParams,
  SessionUpdateParams,
  SkillsCompactSnapshot,
} from "@/protocol/types";

const rpcState = vi.hoisted(() => ({
  handlers: new Map<string, (params: unknown) => void>(),
  ready: new Set<() => void>(),
  status: new Set<(status: "connecting" | "online" | "offline") => void>(),
  handshakeError: new Set<(error: string | null) => void>(),
}));

vi.mock("@/protocol/client", () => ({
  rpc: {
    on: (name: string, handler: (params: unknown) => void) => {
      rpcState.handlers.set(name, handler);
      return () => rpcState.handlers.delete(name);
    },
    onRequest: vi.fn(),
    call: vi.fn(),
  },
  clientListeners: {
    ready: rpcState.ready,
    status: rpcState.status,
    handshakeError: rpcState.handshakeError,
  },
}));

vi.mock("./prefs", () => ({
  usePrefs: {
    getState: () => ({ workspaces: [], permission: "full", set: vi.fn() }),
    subscribe: vi.fn(),
  },
}));

import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { useBtw } from "./btw";
import { useComposer } from "./composer";
import { useConnection } from "./connection";
import {
  loadOlder,
  loadReadOnlySession,
  openSession,
  resyncSession,
  watchReviewAgent,
} from "./lifecycle";
import { useQueue } from "./queue";
import { RECENT_WORKSPACES_KEY, SESSION_ORDER_KEY, useSessionMeta } from "./session-meta";
import { groupWorkspaces, useSessions } from "./sessions";
import {
  getSubscription,
  isSessionSyncing,
  resetSubscriptionsForTest,
  setResyncHandler,
  subscribeSessionUpdate,
} from "./subscriptions";
import { useTabs } from "./tabs";
import { resolveAsk, resolvePermission, useTranscript } from "./transcript";
import { useUi } from "./ui";
import "./dispatch";

function makeSession(id: string): SessionInfo {
  return {
    id,
    title: `会话 ${id}`,
    model: "test/m",
    cwd: "/tmp",
    engine: "standard",
    autonomy: "default",
    permission: "full",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 1,
    updated_at_ms: 1,
  };
}

function makeAttachResult(
  session: SessionInfo,
  opts: {
    subscriptionId?: string;
    epoch?: number;
    seq?: number;
    pendingText?: string;
    compacting?: boolean;
    queue?: import("@/protocol/types").QueueSnapshot;
    pendingInteractions?: PendingInteraction[];
    skillsCompact?: SkillsCompactSnapshot;
  } = {},
): SessionAttachResult {
  const running = opts.pendingText !== undefined;
  return {
    subscription_id: opts.subscriptionId ?? `sub_${session.id}`,
    epoch: opts.epoch ?? 1,
    seq: opts.seq ?? 10,
    read_only: false,
    snapshot: {
      type: "inline",
      snapshot: {
        session,
        read_only: false,
        queue: opts.queue,
        history: {
          session,
          entries: [],
          has_more: false,
          todos: [],
          plans: [],
          child_calls: [],
          redo_entries: [],
        },
        active_operation: running
          ? {
              operation_id: "op_live",
              kind: "prompt",
              phase: opts.compacting ? "compacting" : "running",
              started_at_ms: 100,
              prompt_id: "p_live",
              pending_text: opts.pendingText,
              pending_reasoning: "",
              mcp_connecting: [],
              compacting: opts.compacting ?? false,
              active_tools: [],
            }
          : undefined,
        btw_turns: [
          {
            operation_id: "op_btw_1",
            request_id: 1,
            question: "旁路问题",
            answer: "旁路回答",
            reasoning: "",
            status: "generating",
          },
        ],
        pending_interactions: opts.pendingInteractions ?? [],
        jobs: [],
        job_outputs: {},
        agents: [],
        skills_compact: opts.skillsCompact,
      },
    },
  };
}

afterEach(() => {
  resetSubscriptionsForTest();
  setResyncHandler((sessionId) => {
    void resyncSession(sessionId).catch(() => undefined);
  });
  useSessions.setState({ list: [], extra: {}, draftSession: null, statuses: {} });
  useSessionMeta.setState({
    orderByCwd: {},
    todoOrderByCwd: {},
    recentWorkspaces: [],
    unread: {},
  });
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  useTabs.setState({ active: null, open: [] });
  useTranscript.setState({
    bySession: {},
    activity: {},
    permissions: {},
    asks: {},
  });
  useBtw.setState({ threads: {} });
  useConnection.setState({ config: null, status: "offline", everOnline: false });
  useComposer.setState({ pending: {}, drafts: {} });
  useQueue.setState({}, true);
  useUi.setState({ skillsWorking: null, compactingSessions: {} });
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe("待发队列", () => {
  const session = makeSession("ses_queue");
  const other = makeSession("ses_other");
  const id = session.id;
  const firstItem = { item_id: "one", shell: false };
  const secondItem = { item_id: "two", shell: false };
  const queue = { version: 1, items: [firstItem] };
  const sent = () =>
    vi
      .mocked(rpc.call)
      .mock.calls.flatMap(([method, params]) => (method === "session/prompt" ? [params] : []));

  async function openRunningSession() {
    let first = true;
    vi.mocked(rpc.call).mockImplementation(async (method, params) => {
      if (method === "session/attach") {
        if ((params as { session_id: string }).session_id !== id) return makeAttachResult(other);
        if (!first)
          return makeAttachResult(session, {
            subscriptionId: "new",
            seq: 20,
            queue: { ...queue, version: 2, paused: "interrupted" },
          });
        first = false;
        return makeAttachResult(session, { pendingText: "", queue });
      }
      if (method === "session/queue") return { queue, previews: ["完成后提交"] };
      if (method === "session/list") return { sessions: [session, other] };
      if (method === "session/history") return { type: "page", page: { entries: [] } };
      if (method === "config/get") return { models: [], agents: [], cwd: "/tmp" };
      return { jobs: [], plugins: [], agents: [], servers: [] };
    });
    useConnection.setState({ status: "online", everOnline: true });
    await openSession(id);
    await vi.waitFor(() => expect(useComposer.getState().pending[id]?.[0].text).toBe("完成后提交"));
  }

  it.each([false, true])(
    "重连恢复为空闲不重放，只展示 Core 暂停的队列（后台：%s）",
    async (background) => {
      await openRunningSession();
      if (background) await openSession(other.id);
      vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => [] }));
      for (const listener of rpcState.status) listener("offline");
      for (const listener of rpcState.status) listener("online");
      for (const listener of rpcState.ready) listener();
      expect(sent()).toEqual([]);
      if (!background) {
        await vi.waitFor(() => expect(useQueue.getState()[id].queue?.paused).toBe("interrupted"));
        expect(useTranscript.getState().bySession[id].running).toBe(false);
      }
      expect(sent()).toEqual([]);
      expect(useComposer.getState().pending[id]).toHaveLength(1);
      expect(useTabs.getState().active).toBe(background ? other.id : id);
    },
  );

  function push(seq: number, update: SessionUpdateParams["update"]) {
    rpcState.handlers.get("session/update")?.({
      session_id: id,
      subscription_id: `sub_${id}`,
      epoch: 1,
      seq,
      update,
    } satisfies SessionUpdateParams);
  }

  function finishPrompt() {
    push(11, {
      type: "prompt_finished",
      prompt_id: "p_live",
      message: { role: "Assistant", content: [] },
      finish_reason: "Stop",
      usage: { input_tokens: 1, output_tokens: 1 },
    });
  }

  function finishOperation(seq: number) {
    push(seq, {
      type: "operation_finished",
      outcome: {
        operation_id: "op_live",
        prompt_id: "p_live",
        kind: "prompt",
        phase: "completed",
        finished_at_ms: 200,
      },
    });
  }

  it("切走后无需为本地队列保活，迟到的事件不能触发补发", async () => {
    await openRunningSession();
    await openSession(other.id);
    await vi.waitFor(() => expect(getSubscription(id)).toBeNull());
    finishPrompt();
    await Promise.resolve();
    expect(useComposer.getState().pending[id]).toHaveLength(1);
    finishOperation(12);
    expect(sent()).toEqual([]);
    expect(useTabs.getState().active).toBe(other.id);
  });

  it("主操作结束不清空提交目标，只有明确主槽释放才算空闲", async () => {
    await openRunningSession();
    finishOperation(11);
    expect(useTranscript.getState().bySession[id]).toMatchObject({ running: false, live: null });
    expect(useTranscript.getState().bySession[id].mainOperationId).toBe("op_live");
    push(12, { type: "main_slot_changed", operation_id: null });
    expect(useTranscript.getState().bySession[id].mainOperationId).toBeNull();
    expect(sent()).toEqual([]);
  });

  it("连续结束只更新运行态，按版本投影领取和出队，旧列表不能回滚", async () => {
    await openRunningSession();
    const items = [firstItem, secondItem];
    push(11, { type: "queue_changed", queue: { version: 2, items } });
    finishPrompt();
    finishOperation(12);
    push(13, { type: "queue_changed", queue: { version: 3, items, submitting: "one" } });
    expect(useComposer.getState().pending[id][0].locked).toBe(true);
    push(14, { type: "main_slot_changed", operation_id: "op_next" });
    push(15, { type: "queue_changed", queue: { version: 4, items: [secondItem] } });
    await Promise.resolve();
    expect(useComposer.getState().pending[id].map((p) => p.key)).toEqual(["two"]);
    expect(useTranscript.getState().bySession[id].mainOperationId).toBe("op_next");
    expect(sent()).toEqual([]);
  });
});

describe("2.0 订阅同步与断线恢复", () => {
  it("用户打开审查子代理后，卸载进度行不会断开共享的只读订阅", async () => {
    const reviewer = { ...makeSession("reviewer"), parent_session_id: "parent" };
    const attach = makeAttachResult(reviewer);
    vi.mocked(rpc.call).mockImplementation(async (method) =>
      method === "session/attach" ? attach : { jobs: [], plugins: [], agents: [], servers: [] },
    );
    const release = watchReviewAgent(reviewer.id);
    await loadReadOnlySession(reviewer.id);
    release?.();
    await Promise.resolve();
    expect(getSubscription(reviewer.id)).toEqual({
      subscriptionId: attach.subscription_id,
      mode: "observe",
    });
    expect(useTabs.getState().active).toBeNull();
  });

  it("首次恢复时仅在会话已不存在时清除选择，断线保留恢复目标", async () => {
    const id = "ses_removed";
    useTabs.getState().add(id);
    const disconnected = new RpcError(ErrorCode.ConnectionClosed, "连接已断开");
    const removed = new RpcError(ErrorCode.SessionNotFound, "会话已删除");
    vi.mocked(rpc.call).mockRejectedValueOnce(disconnected).mockRejectedValueOnce(removed);
    await expect(resyncSession(id)).rejects.toBe(disconnected);
    expect(useTabs.getState().active).toBe(id);
    await expect(resyncSession(id)).rejects.toBe(removed);
    expect(useTabs.getState().active).toBeNull();
  });

  async function attachForUpdates(session: SessionInfo, result = makeAttachResult(session)) {
    vi.mocked(rpc.call).mockImplementation(async (method) =>
      method === "session/attach" ? result : { sessions: [], plugins: [], servers: [] },
    );
    await openSession(session.id);
    let seq = result.seq;
    return (update: SessionUpdateParams["update"]) => {
      rpcState.handlers.get("session/update")?.({
        session_id: session.id,
        subscription_id: result.subscription_id,
        epoch: result.epoch,
        seq: ++seq,
        update,
      } satisfies SessionUpdateParams);
    };
  }

  it.each([
    { type: "context_compacted", method: "soft", tokens_before: 100, tokens_after: 50, full: true },
    { type: "context_compaction_failed", message: "压缩失败" },
  ] as const)("自动压缩期间切回会话，$type 后继续工作且不占用手动压缩入口", async (update) => {
    const session = makeSession("ses_compacting");
    const result = makeAttachResult(session, { pendingText: "", compacting: true });
    const push = await attachForUpdates(session, result);
    const view = () => useTranscript.getState().bySession[session.id];
    expect(view().compactingId).not.toBeNull();
    push(update);
    expect(view()).toMatchObject({ running: true, compactingId: null });
    expect(useUi.getState().compactingSessions[session.id]).toBeUndefined();
  });

  it("另一端在手动压缩时卸载会话，侧栏和压缩占位同步收尾", async () => {
    const session = makeSession("ses_unloaded");
    const push = await attachForUpdates(session);
    push({ type: "operation_started", kind: "compact", operation_id: "op", started_at_ms: 1 });
    push({ type: "context_compaction_started" });
    push({ type: "session_unloaded" });
    const state = useTranscript.getState();
    expect(state.activity[session.id]).toBeUndefined();
    expect(state.bySession[session.id]).toMatchObject({
      readOnly: true,
      running: false,
      compactingId: null,
      blocks: [],
    });
  });

  it("超长末轮首屏即有当前提问、旧轮索引和改动，补读只填提问与尾部之间的缺口", async () => {
    const session = makeSession("split-turn");
    const user = {
      id: "u2",
      at_ms: 2,
      message: { role: "User" as const, content: [{ Text: "第二问" }] },
    };
    const files = [{ path: "src/old.rs", added: 8, removed: 3 }];
    const result = makeAttachResult(session);
    if (result.snapshot.type !== "inline") throw new Error("缺少内联快照");
    result.snapshot.snapshot.history = {
      session,
      entries: [
        { id: "tail", at_ms: 4, message: { role: "Assistant", content: [{ Text: "当前正文" }] } },
      ],
      has_more: true,
      partial_user: user,
      chat: {
        earlier_turns: 1,
        earlier_outline: [{ entry_id: "u1", turn_offset: 0, prompt: "第一问", at_ms: 1 }],
        earlier_changes: [
          {
            tool_call_id: "edit",
            name: "edit",
            at_ms: 3,
            files,
            target: { kind: "entry_diff", id: "result" },
          },
        ],
      },
    };
    const cursors: string[] = [];
    vi.mocked(rpc.call).mockImplementation(async (method, params) => {
      if (method === "session/attach") return result;
      if (method !== "session/history") return { plugins: [], servers: [] };
      cursors.push((params as { page: { before_entry_id: string } }).page.before_entry_id);
      const entries =
        cursors.length === 1
          ? [
              {
                id: "middle",
                at_ms: 3,
                message: {
                  role: "Assistant",
                  content: [
                    { Text: "中间正文" },
                    { ToolCall: { id: "edit", name: "edit", arguments: "{}" } },
                  ],
                },
              },
              {
                id: "result",
                at_ms: 3,
                message: {
                  role: "Tool",
                  content: [{ ToolResult: { tool_call_id: "edit", content: "ok" } }],
                },
                tool: {
                  tool_call_id: "edit",
                  status: "completed",
                  diff: { truncated: true, files: [{ path: files[0].path, hunks: [] }] },
                },
              },
            ]
          : [user];
      return {
        type: "page",
        page: { entries, has_more: true, chat: { entry_changes: { result: files } } },
      };
    });
    const view = () => useTranscript.getState().bySession[session.id];
    await openSession(session.id);
    const { blocks, historyWindow, diffs } = view();
    expect(historyWindow).toMatchObject({
      beforeId: "u2",
      count: 1,
      outline: [{ entry_id: "u1" }],
    });
    expect(blocks[0]).toMatchObject({ kind: "user", entryId: "u2", text: "第二问" });
    expect(diffs).toMatchObject([
      {
        historyDetail: { kind: "entry_diff", id: "result" },
        diff: { files: [{ historyStat: files[0] }] },
      },
    ]);
    expect(cursors).toEqual([]);
    await loadOlder(session.id, () => false);
    expect(view().hasMore).toBe(true);
    expect(view().blocks.find((block) => block.kind === "tool")).toMatchObject({
      toolCallId: "edit",
      diff: { files: [{ historyStat: files[0] }] },
    });
    expect(view().historyWindow).toBe(historyWindow);
    await loadOlder(session.id);
    expect(cursors).toEqual(["tail", "middle"]);
    expect(view().blocks[0]).toBe(blocks[0]);
    expect(view().blocks.filter((b) => b.kind === "user")).toHaveLength(1);
    expect(
      view()
        .blocks.filter((b) => b.kind === "text")
        .map((b) => b.text),
    ).toEqual(["中间正文", "当前正文"]);
    expect(view().historyWindow).toBe(historyWindow);
    expect(view().diffs).toBe(diffs);
    expect(view().hasMore).toBe(false);
  });

  it("切回未变化的会话保留已补齐的轮次，快照更新后以新历史为准", async () => {
    const session = makeSession("ses_long_turn");
    const other = makeSession("ses_other");
    let seq = 1;
    vi.mocked(rpc.call).mockImplementation(async (method, params) => {
      if (method === "session/attach") {
        if ((params as { session_id: string }).session_id === other.id) {
          return makeAttachResult(other);
        }
        const result = makeAttachResult(session, { seq });
        if (result.snapshot.type !== "inline") throw new Error("缺少内联快照");
        result.snapshot.snapshot.history = {
          session,
          entries: [
            {
              id: "reply",
              at_ms: 2,
              message: { role: "Assistant", content: [{ Text: `回复 ${seq}` }] },
            },
          ],
          has_more: true,
        };
        return result;
      }
      if (method === "session/history") {
        return {
          type: "page",
          page: {
            entries: [
              { id: "user", at_ms: 1, message: { role: "User", content: [{ Text: "提问" }] } },
            ],
            has_more: false,
          },
        };
      }
      return { plugins: [], servers: [] };
    });
    const view = () => useTranscript.getState().bySession[session.id];
    await openSession(session.id);
    await loadOlder(session.id);
    const complete = view().blocks;
    expect(complete[0].kind).toBe("user");
    await openSession(other.id);
    await openSession(session.id);
    expect(view().blocks).toBe(complete);
    expect(view().hasMore).toBe(false);
    expect(view().beforeEntryId).toBe("user");
    await openSession(other.id);
    seq++;
    await openSession(session.id);
    expect(view().blocks[0]).toMatchObject({ kind: "text", text: "回复 2" });
    expect(view().beforeEntryId).toBe("reply");
  });

  it("忽略旧 subscription_id、旧 epoch 与重复 seq，出现 seq 缺口或 lagged 仅重同步目标会话", async () => {
    const resynced: string[] = [];
    setResyncHandler((sid) => resynced.push(sid));
    const received: number[] = [];
    const unsubscribe = subscribeSessionUpdate((params) => received.push(params.seq));

    const session = makeSession("ses_sub");
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/attach") {
        return makeAttachResult(session, { subscriptionId: "sub_v1", epoch: 2, seq: 5 });
      }
      if (method === "session/context") {
        return { context_window: 1000, total_tokens: 0, sections: [] };
      }
      return { jobs: [], plugins: [], agents: [], servers: [] };
    });

    await openSession(session.id);
    expect(isSessionSyncing(session.id)).toBe(false);

    const push = (partial: Partial<SessionUpdateParams>) => {
      rpcState.handlers.get("session/update")?.({
        session_id: session.id,
        subscription_id: "sub_v1",
        epoch: 2,
        seq: 6,
        update: { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "a" } },
        ...partial,
      } satisfies SessionUpdateParams);
    };

    // 旧订阅、旧 epoch 与 <=5 的重复 seq 都必须忽略。
    push({ subscription_id: "sub_old", seq: 6 });
    push({ epoch: 1, seq: 6 });
    push({ seq: 5 });
    expect(received).toEqual([]);

    // 连续 seq=6 正常投递；重复 seq=6 被忽略。
    push({ seq: 6 });
    push({ seq: 6 });
    expect(received).toEqual([6]);

    // 出现 seq 缺口（6 -> 8）触发该会话定向重同步。
    push({ seq: 8 });
    expect(resynced).toEqual([session.id]);
    expect(isSessionSyncing(session.id)).toBe(true);

    // 收到 session/subscription_lagged 同样仅触发目标会话重同步。
    const lagged: SessionSubscriptionLaggedParams = {
      session_id: session.id,
      subscription_id: "sub_v1",
      epoch: 2,
      expected_seq: 9,
      latest_seq: 50,
    };
    rpcState.handlers.get("session/subscription_lagged")?.(lagged);
    expect(resynced).toEqual([session.id, session.id]);
    unsubscribe();
  });

  it("offline 保留运行态视图并标记 syncing，不触发伪中断；ready 重连后恢复 live 投影与交互", async () => {
    const session = makeSession("ses_reconnect");
    const askInteraction: PendingInteraction = {
      interaction_id: "int_ask_1",
      session_id: session.id,
      source_session_id: session.id,
      operation_id: "op_live",
      created_at_ms: 10,
      payload: {
        kind: "ask",
        params: {
          session_id: session.id,
          prompt_id: "p_live",
          request_id: "req_1",
          questions: [
            {
              id: "q1",
              header: "确认",
              question: "继续吗？",
              options: [{ label: "是" }],
              multi: false,
            },
          ],
        },
      },
    };
    const skillsSnap: SkillsCompactSnapshot = {
      operation_id: "op_skills",
      session_id: session.id,
      action: "missing",
      phase: "generating",
      completed: 2,
      total: 5,
      skipped: 0,
    };
    let attachCount = 0;
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/attach") {
        attachCount += 1;
        return makeAttachResult(session, {
          subscriptionId: `sub_${attachCount}`,
          epoch: 1,
          seq: attachCount * 10,
          pendingText: attachCount === 1 ? "前半段" : "前半段+断线期间续写",
          pendingInteractions: attachCount === 1 ? [] : [askInteraction],
          skillsCompact: skillsSnap,
        });
      }
      if (method === "session/list") return { sessions: [session], statuses: [] };
      if (method === "config/get") return { models: [], agents: [], cwd: "/tmp" };
      if (method === "session/context") {
        return { context_window: 1000, total_tokens: 0, sections: [] };
      }
      if (method === "web/state_get") return { workspaces: [], pinned: [], collapsed: [] };
      return { jobs: [], plugins: [], agents: [], servers: [] };
    });

    useConnection.setState({ status: "online", everOnline: true });
    await openSession(session.id);
    expect(useTranscript.getState().bySession[session.id]?.running).toBe(true);
    expect(useBtw.getState().threads[session.id]?.turns[0]?.status).toBe("generating");

    // 模拟断线：视图仍保留运行态与旁路生成态，不插伪错误，但订阅进入 syncing。
    for (const listener of rpcState.status) listener("offline");
    expect(isSessionSyncing(session.id)).toBe(true);
    expect(useTranscript.getState().bySession[session.id]?.running).toBe(true);
    expect(
      useTranscript
        .getState()
        .bySession[session.id]?.blocks.some((b) => b.kind === "status" && b.tone === "error"),
    ).toBe(false);
    expect(useBtw.getState().threads[session.id]?.turns[0]?.status).toBe("generating");
    expect(useUi.getState().skillsWorking).toBe(session.id);
    expect(
      useTranscript
        .getState()
        .bySession[session.id]?.blocks.some(
          (b) => b.kind === "note" && b.body?.kind === "skills-compact" && b.loading === true,
        ),
    ).toBe(true);

    // 模拟重连：先置回 online，再触发 ready，自动重新 session/attach 恢复断线期间内容与交互。
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue({ ok: true, json: async () => [] }));
    for (const listener of rpcState.status) listener("online");
    for (const listener of rpcState.ready) listener();
    await vi.waitFor(() => expect(attachCount).toBeGreaterThanOrEqual(2));
    await vi.waitFor(() =>
      expect(useTranscript.getState().asks[session.id]?.[0]?.request_id).toBe("req_1"),
    );
    const liveText = useTranscript
      .getState()
      .bySession[session.id]?.blocks.filter((b) => b.kind === "text")
      .map((b) => b.text)
      .join("");
    expect(liveText).toContain("前半段+断线期间续写");
    expect(isSessionSyncing(session.id)).toBe(false);
  });

  it("另一端新建会话时合并刷新，列表在途的状态和标题更新不回退，也不切换当前页", async () => {
    vi.useFakeTimers();
    try {
      const local = makeSession("local");
      const remote = makeSession("remote");
      useTabs.setState({ active: local.id, open: [local.id] });
      useSessions.setState({ list: [local] });
      useConnection.setState({ status: "online", everOnline: true });
      const notify = rpcState.handlers.get("session/status_updated");
      const response = Promise.withResolvers<unknown>();
      vi.mocked(rpc.call).mockReturnValue(response.promise);
      const running: SessionStatusSummary = {
        session_id: remote.id,
        version: 2,
        state: "running",
        active_operation_id: "op_remote",
        active_operation_kind: "prompt",
      };
      notify?.({ session_id: remote.id, version: 1, state: "idle" });
      notify?.(running);
      await vi.advanceTimersByTimeAsync(500);
      expect(rpc.call).toHaveBeenCalledWith("session/list", {});
      notify?.({ ...running, version: 3, title: "手机会话" });
      response.resolve({ sessions: [remote, local], statuses: [running] });
      await vi.advanceTimersByTimeAsync(500);
      expect(useSessions.getState().list[0]).toMatchObject({ id: remote.id, title: "手机会话" });
      expect(useSessions.getState().statuses[remote.id]?.state).toBe("running");
      notify?.({ session_id: remote.id, version: 4, state: "idle" });
      await vi.advanceTimersByTimeAsync(500);
      expect(useSessions.getState().statuses[remote.id]?.state).toBe("idle");
      expect(useTabs.getState().active).toBe(local.id);
      expect(rpc.call).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("当前会话只收到另一端的运行摘要时补回实时内容，正常到达的事件不重复附着", async () => {
    vi.useFakeTimers();
    try {
      const session = makeSession("shared");
      const id = session.id;
      useConnection.setState({ status: "online", everOnline: true });
      vi.mocked(rpc.call).mockImplementation(async (method) => {
        if (method === "session/attach") {
          return makeAttachResult(session, { pendingText: "正在生成", subscriptionId: "new" });
        }
        return { plugins: [] };
      });
      vi.mocked(rpc.call).mockResolvedValueOnce(makeAttachResult(session));
      await openSession(id);
      useSessions.getState().upsert(session);
      const notify = rpcState.handlers.get("session/status_updated");
      notify?.({
        session_id: id,
        version: 2,
        state: "running",
        active_operation_id: "op_live",
        active_operation_kind: "prompt",
      });
      await vi.advanceTimersByTimeAsync(1500);
      expect(useTranscript.getState().bySession[id]?.running).toBe(true);
      expect(getSubscription(id)?.subscriptionId).toBe("new");
      notify?.({ session_id: id, version: 3, state: "idle" });
      rpcState.handlers.get("session/update")?.({
        session_id: id,
        subscription_id: "new",
        epoch: 1,
        seq: 11,
        update: {
          type: "operation_finished",
          outcome: { operation_id: "op_live", phase: "completed" },
        },
      });
      await vi.advanceTimersByTimeAsync(1500);
      expect(useTranscript.getState().bySession[id]?.running).toBe(false);
      const attaches = vi.mocked(rpc.call).mock.calls.filter(([m]) => m === "session/attach");
      expect(attaches).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("session/status_updated 按单调 version 合并，不被陈旧 session/list 覆盖", async () => {
    const s = makeSession("ses_ver");
    const newer: SessionStatusSummary = {
      session_id: s.id,
      version: 5,
      state: "running",
      active_operation_id: "op_5",
      active_operation_kind: "prompt",
      pending_interactions: 1,
      pending_plans: 0,
      title: "新标题",
      updated_at_ms: 50,
    };
    const older: SessionStatusSummary = {
      session_id: s.id,
      version: 2,
      state: "idle",
      pending_interactions: 0,
      pending_plans: 0,
      title: "旧标题",
      updated_at_ms: 20,
    };

    rpcState.handlers.get("session/status_updated")?.(newer);
    expect(useSessions.getState().statuses[s.id]?.version).toBe(5);
    expect(useSessions.getState().statuses[s.id]?.state).toBe("running");

    vi.mocked(rpc.call).mockResolvedValueOnce({
      sessions: [s],
      statuses: [older],
    });
    await useSessions.getState().refresh();
    expect(useSessions.getState().statuses[s.id]?.version).toBe(5);
    expect(useSessions.getState().statuses[s.id]?.state).toBe("running");
    expect(useSessions.getState().list[0].updated_at_ms).toBe(50);
  });

  it("其他端删除会话时，删除时间不算新活动，迟到的列表不会把它排回首位", async () => {
    const recent = { ...makeSession("recent"), updated_at_ms: 2 };
    const old = makeSession("old");
    const sessions = [recent, old];
    useSessions.setState({ list: sessions });
    vi.mocked(rpc.call).mockResolvedValueOnce({ sessions });
    const refreshing = useSessions.getState().refresh();
    useSessions.getState().applyStatus({
      session_id: old.id,
      state: "deleted",
      version: 3,
      updated_at_ms: 100,
    });
    expect(useSessions.getState().list).toEqual([recent]);
    await refreshing;
    expect(useSessions.getState().list).toEqual([recent]);
  });

  it("相同时间的会话按创建时间和 ID 稳定排序，搜索保持手动排序后的相对位置", () => {
    const a = { ...makeSession("a"), updated_at_ms: 2 };
    const b = { ...makeSession("b"), updated_at_ms: 2 };
    const c = { ...makeSession("c"), title: "不匹配", updated_at_ms: 2, created_at_ms: 2 };
    const ids = (query: string, order = {}) =>
      groupWorkspaces([b, a, c], [], query, order)[0].sessions.map((session) => session.id);
    expect(ids("")).toEqual(["c", "a", "b"]);
    const manual = { [a.cwd]: { ids: ["b", "c"], manual: true } };
    expect(ids("", manual)).toEqual(["b", "a", "c"]);
    expect(ids("会话", manual)).toEqual(["b", "a"]);
  });

  it("断线重连（含重启 Core 版本号归零）后新连接状态摘要覆盖旧版本并清理陈旧条目", async () => {
    const active = makeSession("ses_restart_a");
    const stale = makeSession("ses_restart_b");
    const notify = rpcState.handlers.get("session/status_updated");

    notify?.({
      session_id: active.id,
      version: 10,
      state: "idle",
      pending_interactions: 0,
      pending_plans: 0,
    } satisfies SessionStatusSummary);
    notify?.({
      session_id: stale.id,
      version: 8,
      state: "running",
      active_operation_id: "op_old",
      active_operation_kind: "prompt",
      pending_interactions: 0,
      pending_plans: 0,
    } satisfies SessionStatusSummary);

    // 断线期间保留已有状态展示，不立即闪屏清空。
    for (const listener of rpcState.status) listener("offline");
    expect(useSessions.getState().statuses[active.id]?.version).toBe(10);
    expect(useSessions.getState().statuses[stale.id]?.state).toBe("running");

    // 重连到重启后的 Core：版本号重新从 1 开始，新 running 状态必须立即生效。
    notify?.({
      session_id: active.id,
      version: 1,
      state: "running",
      active_operation_id: "op_new",
      active_operation_kind: "prompt",
      pending_interactions: 0,
      pending_plans: 0,
    } satisfies SessionStatusSummary);
    expect(useSessions.getState().statuses[active.id]?.version).toBe(1);
    expect(useSessions.getState().statuses[active.id]?.state).toBe("running");

    // 新连接的 session/list 清理旧连接遗留的陈旧 running 条目，且同连接内仍按版本号防回退。
    vi.mocked(rpc.call).mockResolvedValueOnce({
      sessions: [active, stale],
      statuses: [
        {
          session_id: active.id,
          version: 0,
          state: "idle",
          pending_interactions: 0,
          pending_plans: 0,
        },
      ],
    });
    await useSessions.getState().refresh();
    expect(useSessions.getState().statuses[active.id]?.version).toBe(1);
    expect(useSessions.getState().statuses[active.id]?.state).toBe("running");
    expect(useSessions.getState().statuses[stale.id]).toBeUndefined();
  });

  it("侧栏仅在工作结束时上提组内会话，工作区顺序始终稳定", async () => {
    const first = { ...makeSession("first"), cwd: "/first", updated_at_ms: 3 };
    const recent = { ...makeSession("recent"), updated_at_ms: 2 };
    const working = makeSession("working");
    const sessions = [first, recent, working];
    const notify = rpcState.handlers.get("session/status_updated");
    const running: SessionStatusSummary = {
      session_id: working.id,
      version: 1,
      state: "running",
      active_operation_id: "op_work",
      active_operation_kind: "retry",
      pending_interactions: 0,
      pending_plans: 0,
    };
    const groups = () => {
      const { orderByCwd, recentWorkspaces } = useSessionMeta.getState();
      const { list, extra } = useSessions.getState();
      return groupWorkspaces(
        [...Object.values(extra), ...list],
        [],
        "",
        orderByCwd,
        [],
        recentWorkspaces,
      ).map((group) => group.sessions.map((session) => session.id));
    };
    vi.mocked(rpc.call).mockResolvedValueOnce({ sessions });
    await useSessions.getState().refresh();
    expect(groups()).toEqual([["first"], ["recent", "working"]]);

    notify?.(running);
    notify?.({ ...running, version: 2, title: "新标题", updated_at_ms: 10 });
    vi.mocked(rpc.call).mockResolvedValueOnce({
      sessions: [{ ...working, updated_at_ms: 10 }, first, recent],
    });
    await useSessions.getState().refresh();
    expect(groups()).toEqual([["first"], ["recent", "working"]]);
    expect(useSessionMeta.getState().orderByCwd).toEqual({});

    // 断线前已知会话正在工作，重连时只从 session/list 读到它结束。
    const finished: SessionStatusSummary = {
      session_id: working.id,
      version: 3,
      state: "idle",
      pending_interactions: 0,
      pending_plans: 0,
    };
    vi.mocked(rpc.call).mockResolvedValueOnce({ sessions, statuses: [finished] });
    await useSessions.getState().refresh();
    expect(groups()).toEqual([["first"], ["working", "recent"]]);
    expect(useSessionMeta.getState().unread[working.id]).toBe(true);
    expect(useSessionMeta.getState().orderByCwd).toEqual({});

    // 后续工作结束标记为未读（在侧栏进入活跃/未读分区），但不改写已读区的手动顺序。
    useSessionMeta
      .getState()
      .reorder(working.cwd, [working.id, recent.id], recent.id, working.id, "before");
    useSessionMeta.getState().markRead(working.id);
    notify?.(finished);
    expect(groups()).toEqual([["first"], ["recent", "working"]]);

    notify?.({ ...running, version: 4, active_operation_id: "op_next" });
    notify?.({ ...finished, version: 5 });
    expect(useSessionMeta.getState().unread[working.id]).toBe(true);
    expect(groups()).toEqual([["first"], ["recent", "working"]]);

    // 刷新时发现的新工作区追加在末尾，已有工作区保持原位。
    const added = { ...makeSession("added"), cwd: "/new", updated_at_ms: 20 };
    vi.mocked(rpc.call).mockResolvedValueOnce({ sessions: [added, working, first, recent] });
    await useSessions.getState().refresh();
    expect(groups()).toEqual([["first"], ["recent", "working"], ["added"]]);
    expect(useSessionMeta.getState().recentWorkspaces).toEqual(["/first", "/tmp", "/new"]);
  });

  it("resolvePermission / resolveAsk 发送 session/interaction_reply 并在 interaction_resolved 后关闭", async () => {
    const session = makeSession("ses_int");
    useTranscript.getState().ensureView(session);
    vi.mocked(rpc.call).mockResolvedValue({ settled: true, already_settled: false });

    rpcState.handlers.get("session/update")?.({
      session_id: session.id,
      subscription_id: "sub_i",
      epoch: 1,
      seq: 1,
      update: {
        type: "interaction_requested",
        interaction: {
          interaction_id: "int_perm_1",
          session_id: session.id,
          source_session_id: session.id,
          operation_id: "op_1",
          created_at_ms: 1,
          payload: {
            kind: "permission",
            params: {
              session_id: session.id,
              prompt_id: "p1",
              request_id: "req_perm",
              tool_call_id: "tc_1",
              tool_name: "bash",
              title: "执行命令",
              dangerous: false,
              options: [{ id: "allow_once", label: "允许", kind: "allow_once" }],
            },
          },
        },
      },
    } satisfies SessionUpdateParams);

    expect(useTranscript.getState().permissions[session.id]?.[0]?.request_id).toBe("req_perm");
    resolvePermission(session.id, "req_perm", "allow_once");
    expect(rpc.call).toHaveBeenCalledWith("session/interaction_reply", {
      session_id: session.id,
      operation_id: "op_1",
      interaction_id: "int_perm_1",
      resolution: {
        status: "answered",
        answer: { kind: "permission", result: { option_id: "allow_once" } },
      },
    });

    // 另一条 ask 交互经 interaction_resolved 通知自动关闭。
    rpcState.handlers.get("session/update")?.({
      session_id: session.id,
      subscription_id: "sub_i",
      epoch: 1,
      seq: 2,
      update: {
        type: "interaction_requested",
        interaction: {
          interaction_id: "int_ask_2",
          session_id: session.id,
          source_session_id: session.id,
          operation_id: "op_1",
          created_at_ms: 2,
          payload: {
            kind: "ask",
            params: {
              session_id: session.id,
              prompt_id: "p1",
              request_id: "req_ask_2",
              questions: [
                {
                  id: "q1",
                  header: "确认",
                  question: "方案？",
                  options: [{ label: "A" }],
                  multi: false,
                },
              ],
            },
          },
        },
      },
    } satisfies SessionUpdateParams);
    expect(useTranscript.getState().asks[session.id]?.[0]?.request_id).toBe("req_ask_2");

    // 确认 resolveAsk 提交结构化回答；未应答的也可由 interaction_resolved 清除。
    resolveAsk(session.id, "req_ask_2", { answers: [{ id: "q1", selected: ["A"] }] });
    expect(rpc.call).toHaveBeenCalledWith("session/interaction_reply", {
      session_id: session.id,
      operation_id: "op_1",
      interaction_id: "int_ask_2",
      resolution: {
        status: "answered",
        answer: {
          kind: "ask",
          result: { answers: [{ id: "q1", selected: ["A"] }] },
        },
      },
    });

    rpcState.handlers.get("session/update")?.({
      session_id: session.id,
      subscription_id: "sub_i",
      epoch: 1,
      seq: 3,
      update: {
        type: "interaction_resolved",
        interaction_id: "int_ask_2",
        source_session_id: session.id,
        operation_id: "op_1",
        resolution: { status: "cancelled" },
      },
    } satisfies SessionUpdateParams);
    expect(useTranscript.getState().asks[session.id] ?? []).toHaveLength(0);
  });
});
