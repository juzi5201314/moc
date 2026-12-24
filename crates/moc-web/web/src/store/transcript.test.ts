import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { SessionInfo, SessionUpdate, SessionUpdateParams } from "@/protocol/types";

const handlers = vi.hoisted(() => new Map<string, (params: SessionUpdateParams) => void>());
vi.mock("@/protocol/client", () => ({
  rpc: {
    on: (name: string, handler: (params: SessionUpdateParams) => void) =>
      handlers.set(name, handler),
    onRequest: vi.fn(),
    call: vi.fn(),
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

vi.mock("./prefs", () => ({
  usePrefs: {
    getState: () => ({ workspaces: [], permission: "full", set: vi.fn() }),
    subscribe: vi.fn(),
  },
}));

import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { hasOwnPrompt, reanswerAsk, retrySession, sendPrompt } from "./actions";
import { useComposer } from "./composer";
import { closeSession, loadOlder, openSession, reloadReadOnly } from "./lifecycle";
import { SESSION_UNREAD_KEY, useSessionMeta } from "./session-meta";
import { resetSubscriptionsForTest } from "./subscriptions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";
import { useTurn, useTurnIds } from "./turns";
import { cancelViewReads, startViewReads } from "./view-reads";

const info: SessionInfo = {
  id: "batch-test",
  title: "合帧测试",
  model: "m",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/tmp",
  created_at_ms: 0,
  updated_at_ms: 0,
};
/** 上下文事件会顺带重读 `session/context`；只关心提示 RPC 的用例用它应答。 */
const CONTEXT = { context_window: 100, total_tokens: 0, sections: [] };
let testSeq = 1;
function send(update: SessionUpdate): void {
  handlers.get("session/update")?.({
    session_id: info.id,
    subscription_id: "test-sub",
    epoch: 1,
    seq: testSeq++,
    update,
  });
}
function delta(text: string, type: "text" | "reasoning" = "text"): void {
  send({ type: "assistant_delta", prompt_id: "p", delta: { type, delta: text } });
}
function contents(): string[] {
  return useTranscript
    .getState()
    .bySession[info.id].blocks.flatMap((block) =>
      block.kind === "text" || block.kind === "reasoning" ? [block.text] : [],
    );
}

describe("提示失败收尾", () => {
  const authenticationError = "HTTP 401: Invalid API key; update provider credentials";
  const errors = () =>
    useTranscript
      .getState()
      .bySession[info.id].blocks.filter(
        (block) => block.kind === "status" && block.tone === "error",
      );
  const finished = (): SessionUpdate => ({
    type: "prompt_finished",
    prompt_id: "p",
    message: { role: "Assistant", content: [] },
    finish_reason: { Other: "error" },
    usage: { input_tokens: 0, output_tokens: 0 },
  });
  const expectIdle = () => {
    const state = useTranscript.getState();
    expect(state.bySession[info.id].running).toBe(false);
    expect(state.bySession[info.id].live).toBeNull();
    expect(state.activity[info.id]).toBeUndefined();
    expect(hasOwnPrompt(info.id)).toBe(false);
  };

  afterEach(() => vi.mocked(rpc.call).mockReset());

  it.each(["send", "retry"])("%s 失败后仍回填用户消息 ID，允许编辑回退", async (action) => {
    useTranscript.getState().ensureView(info);
    startViewReads(info.id);
    if (action === "retry") useTranscript.getState().localUser(info.id, "你好 #1", []);
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/context") return CONTEXT;
      if (method === "session/list") return { sessions: [] };
      if (method === "session/history")
        return {
          type: "page",
          page: {
            entries: [
              {
                id: "saved-user",
                at_ms: 1,
                message: {
                  role: "User",
                  content: [
                    { Text: "你好 #1" },
                    {
                      Text: '<moc-attachment kind="image" ref="#1">\n[Image #1]\n</moc-attachment>',
                    },
                    { Text: "[image omitted]" },
                  ],
                },
              },
            ],
            has_more: false,
          },
        };
      throw new Error(authenticationError);
    });
    if (action === "send") await sendPrompt(info.id, [{ type: "text", text: "你好 #1" }]);
    else await retrySession(info.id);
    await vi.waitFor(() =>
      expect(
        useTranscript.getState().bySession[info.id].blocks.find((block) => block.kind === "user"),
      ).toMatchObject({ entryId: "saved-user" }),
    );
    expectIdle();
    cancelViewReads(info.id);
  });

  it.each([true, false])("认证失败只显示一个错误，兼容缺少结束事件：%s", async (emitFinished) => {
    useTranscript.getState().ensureView(info);
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/context") return CONTEXT;
      if (method === "session/list") return { sessions: [] };
      if (method === "session/history")
        return { type: "page", page: { entries: [], has_more: false } };
      send({ type: "prompt_started", prompt_id: "p", model: "m", at_ms: Date.now() });
      send({ type: "error", prompt_id: "p", message: authenticationError, retryable: false });
      if (emitFinished) send(finished());
      throw new Error(authenticationError);
    });
    await sendPrompt(info.id, [{ type: "text", text: "你好" }]);
    expectIdle();
    expect(errors()).toHaveLength(1);
    expect(errors()[0]).toMatchObject({ text: authenticationError });
    // 同回合重试应替换掉上一次的终态错误与失败尾注，不再叠加多张错误提示。
    await retrySession(info.id);
    expectIdle();
    expect(errors()).toHaveLength(1);
    expect(
      vi
        .mocked(rpc.call)
        .mock.calls.map(([method]) => method)
        .filter((method) => method !== "session/context"),
    ).toEqual([
      "session/prompt",
      "session/history",
      "session/list",
      "session/retry",
      "session/history",
      "session/list",
    ]);
    expect(
      useTranscript.getState().bySession[info.id].blocks.filter((block) => block.kind === "footer"),
    ).toHaveLength(1);
  });

  it.each(["send", "retry", "reask"])(
    "没有错误推送时 %s 仍报告失败且不受旧错误影响",
    async (action) => {
      useTranscript.getState().ensureView(info);
      useTranscript.getState().localStatus(info.id, "error", "上次错误");
      vi.mocked(rpc.call).mockImplementation(async (method) => {
        if (method === "session/context") return CONTEXT;
        if (method === "session/list") return { sessions: [] };
        if (method === "session/history")
          return { type: "page", page: { entries: [], has_more: false } };
        send({ type: "prompt_started", prompt_id: "p", model: "m", at_ms: Date.now() });
        throw new Error(authenticationError);
      });
      if (action === "send") await sendPrompt(info.id, [{ type: "text", text: "你好" }]);
      else if (action === "retry") await retrySession(info.id);
      else await reanswerAsk(info.id, "ask_1");
      expectIdle();
      // 新回合（send）保留上一回合的历史错误；同回合（retry / reask）清掉旧错误后只显示本次失败。
      const expectedCount = action === "send" ? 2 : 1;
      expect(errors()).toHaveLength(expectedCount);
      expect(errors().at(-1)).toMatchObject({ text: expect.stringContaining(authenticationError) });
    },
  );

  it("空输入不请求；认证恢复后可以继续正常发送", async () => {
    useTranscript.getState().ensureView(info);
    vi.mocked(rpc.call).mockRejectedValueOnce(new Error(authenticationError));
    await sendPrompt(info.id, []);
    expect(rpc.call).not.toHaveBeenCalled();
    await sendPrompt(info.id, [{ type: "text", text: "失败" }]);
    expectIdle();
    expect(errors()).toHaveLength(1);
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method !== "session/prompt") return {};
      send({ type: "prompt_started", prompt_id: "p", model: "m", at_ms: Date.now() });
      const update = finished();
      if (update.type !== "prompt_finished") throw new Error("结束事件");
      update.finish_reason = "Stop";
      update.message.content = [{ Text: "恢复成功" }];
      send(update);
      return {};
    });
    await sendPrompt(info.id, [{ type: "text", text: "恢复" }]);
    expectIdle();
    expect(errors()).toHaveLength(1);
    expect(contents()).toContain("恢复成功");
  });

  it("发送在落盘前被后端拒绝时撤回未送达气泡、还原草稿且不残留错误与 Retry", async () => {
    useTranscript.getState().ensureView(info);
    useComposer.getState().clearDraft(info.id);
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/context") return CONTEXT;
      if (method === "session/list") return { sessions: [] };
      if (method === "session/history")
        return { type: "page", page: { entries: [], has_more: false } };
      send({
        type: "operation_started",
        operation_id: "op-reject",
        kind: "prompt",
        started_at_ms: 1,
      });
      send({
        type: "operation_finished",
        outcome: {
          operation_id: "op-reject",
          kind: "prompt",
          phase: "failed",
          error: "会话错误：蜂群已挂起，请先恢复工作",
          finished_at_ms: 2,
        },
      });
      throw new RpcError(ErrorCode.InternalError, "会话错误：蜂群已挂起，请先恢复工作", {
        prompt_started: false,
      });
    });
    await sendPrompt(info.id, [{ type: "text", text: "帮我总结一下" }]);
    expectIdle();
    expect(
      useTranscript.getState().bySession[info.id].blocks.filter((block) => block.kind === "user"),
    ).toHaveLength(0);
    expect(errors()).toHaveLength(0);
    expect(useComposer.getState().drafts[info.id]?.text).toBe("帮我总结一下");
    useComposer.getState().clearDraft(info.id);
  });

  it("retry 收到服务端 InvalidParams 拒绝时不向对话末尾叠加红叉错误", async () => {
    useTranscript.getState().ensureView(info);
    vi.mocked(rpc.call).mockImplementation(async (method) => {
      if (method === "session/context") return CONTEXT;
      if (method === "session/list") return { sessions: [] };
      if (method === "session/history")
        return { type: "page", page: { entries: [], has_more: false } };
      throw new RpcError(
        ErrorCode.InvalidParams,
        "上一轮已正常结束，没有可重试的内容；请直接发送新消息",
      );
    });
    await retrySession(info.id);
    expectIdle();
    expect(errors()).toHaveLength(0);
  });
});

afterEach(() => {
  cancelViewReads(info.id);
  useTranscript.getState().interruptAll();
  useTranscript.setState({ bySession: {}, activity: {}, permissions: {}, asks: {} });
  localStorage.removeItem(SESSION_UNREAD_KEY);
  resetSubscriptionsForTest();
  useSessionMeta.setState({ orderByCwd: {}, unread: {} });
  vi.useRealTimers();
});

describe("流式合帧", () => {
  it("关闭仍在加载的标签后丢弃迟到快照且仅 detach 不误发 unload", async () => {
    const pendingChunk = Promise.withResolvers<unknown>();
    const started = Promise.withResolvers<void>();
    const call = vi.mocked(rpc.call);
    call.mockImplementation(async (method) => {
      if (method === "session/attach") {
        return {
          subscription_id: "sub_inflight",
          epoch: 1,
          seq: 0,
          read_only: false,
          snapshot: {
            type: "chunk",
            transfer_id: "t1",
            offset: 0,
            data: "{",
            next_offset: 1,
          },
        };
      }
      if (method === "session/history") {
        started.resolve();
        return pendingChunk.promise;
      }
      return { jobs: [], plugins: [], sessions: [] };
    });
    const loading = openSession(info.id);
    await started.promise;
    const closing = closeSession(info.id);
    pendingChunk.resolve({
      type: "chunk",
      transfer_id: "t1",
      offset: 1,
      data: "}",
      next_offset: null,
    });
    await Promise.all([loading, closing]);
    expect(useTabs.getState().open).not.toContain(info.id);
    expect(useTranscript.getState().bySession[info.id]).toBeUndefined();
    expect(call).toHaveBeenCalledWith("session/detach", {
      session_id: info.id,
      subscription_id: "sub_inflight",
    });
    expect(call).not.toHaveBeenCalledWith("session/unload", expect.anything());

    for (const readOnly of [false, true]) {
      call.mockReset();
      resetSubscriptionsForTest();
      const firstAttach = Promise.withResolvers<unknown>();
      let attaches = 0;
      const makeAttach = (subId: string, title: string) => ({
        subscription_id: subId,
        epoch: 1,
        seq: 0,
        read_only: readOnly,
        snapshot: {
          type: "inline",
          snapshot: {
            session: { ...info, title },
            read_only: readOnly,
            history: {
              session: { ...info, title },
              entries: [],
              has_more: false,
              todos: [{ phase: "执行", items: [{ task: "保留任务", status: "pending" }] }],
              goal: { id: "g", objective: "保留目标", phase: "active" },
            },
          },
        },
      });
      call.mockImplementation(async (method) => {
        if (method === "session/attach") {
          attaches += 1;
          if (attaches === 1) return firstAttach.promise;
          return makeAttach("sub_2", "重新打开");
        }
        return { jobs: [], plugins: [], sessions: [] };
      });
      const first = openSession(info.id, { readOnly });
      const closingSecond = closeSession(info.id);
      const reopened = openSession(info.id, { readOnly });
      expect(attaches).toBe(1);
      firstAttach.resolve(makeAttach("sub_1", "首次"));
      await Promise.all([first, closingSecond, reopened]);
      expect(attaches).toBe(2);
      expect(useTabs.getState().open).toContain(info.id);
      expect(useTranscript.getState().bySession[info.id].info.title).toBe("重新打开");
      expect(useTranscript.getState().bySession[info.id].todos[0].items[0].task).toBe("保留任务");
      expect(useTranscript.getState().bySession[info.id].goal?.objective).toBe("保留目标");
      expect(call).toHaveBeenCalledWith(
        "session/attach",
        expect.objectContaining({
          session_id: info.id,
          mode: readOnly ? "observe" : "control",
          fallback_observe: !readOnly,
        }),
      );
      // 未提交的 attach 中途取消只 detach，绝不误发 unload。
      expect(call.mock.calls.filter(([method]) => method === "session/unload")).toHaveLength(0);
      await closeSession(info.id);
    }

    for (const [read, payload] of [
      [loadOlder, { type: "page", page: { session: info, entries: [], has_more: false } }],
      [
        reloadReadOnly,
        {
          subscription_id: "sub_old",
          epoch: 1,
          seq: 0,
          read_only: true,
          snapshot: {
            type: "inline",
            snapshot: {
              session: info,
              read_only: true,
              history: { session: info, entries: [], has_more: false },
            },
          },
        },
      ],
    ] as const) {
      const response = Promise.withResolvers<unknown>();
      call.mockReset().mockReturnValue(response.promise);
      useTranscript.getState().ensureView(info);
      useTranscript.getState().mutate(info.id, (view) => {
        view.hasMore = true;
        view.beforeEntryId = "old";
      });
      const old = read(info.id);
      useTranscript.getState().drop(info.id);
      useTranscript.getState().ensureView({ ...info, title: "新视图" });
      useTranscript.getState().localUser(info.id, "新正文", []);
      useTranscript.getState().mutate(info.id, (view) => {
        view.beforeEntryId = "new";
        view.loadingOlder = true;
      });
      response.resolve(payload);
      await old;
      const view = useTranscript.getState().bySession[info.id];
      expect(view.info.title).toBe("新视图");
      expect(view.blocks).toHaveLength(1);
      expect(view.beforeEntryId).toBe("new");
      expect(view.loadingOlder).toBe(true);
    }
  });
  it("按帧提交同通道增量，控制事件和断线前完整落定，不复活已关闭视图", () => {
    vi.useFakeTimers();
    useTranscript.getState().ensureView(info);
    useTranscript.getState().localUser(info.id, "历史提问", []);
    useTranscript.getState().localUser(info.id, "当前提问", []);
    send({ type: "prompt_started", prompt_id: "p", model: "m", at_ms: Date.now() });
    const listRender = vi.fn();
    const pastRender = vi.fn();
    const liveRender = vi.fn();
    const ids = renderHook(() => {
      listRender();
      return useTurnIds(info.id);
    });
    const [pastId, liveId] = ids.result.current;
    const past = renderHook(() => {
      pastRender();
      return useTurn(info.id, pastId);
    });
    const live = renderHook(() => {
      liveRender();
      return useTurn(info.id, liveId);
    });
    const counts = [
      listRender.mock.calls.length,
      pastRender.mock.calls.length,
      liveRender.mock.calls.length,
    ];
    const changes = vi.fn();
    const unsubscribe = useTranscript.subscribe(changes);
    try {
      delta("一");
      delta("二");
      expect(changes).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(16));
      expect(changes).toHaveBeenCalledTimes(1);
      expect(contents()).toEqual(["一二"]);
      expect(listRender).toHaveBeenCalledTimes(counts[0]);
      expect(pastRender).toHaveBeenCalledTimes(counts[1]);
      expect(liveRender.mock.calls.length).toBeGreaterThan(counts[2]);
      act(() => {
        delta("思考", "reasoning");
        delta("三");
      });
      expect(contents()).toEqual(["一二", "思考"]);
      act(() => send({ type: "generation_started", prompt_id: "p" }));
      expect(contents().join("")).toContain("三");
      act(() => {
        for (const block_id of ["r:text:0", "r:text:1"]) {
          send({
            type: "assistant_delta",
            prompt_id: "p",
            block_id,
            delta: { type: "text", delta: "同文" },
          });
        }
        vi.advanceTimersByTime(16);
      });
      expect(contents().slice(-2)).toEqual(["同文", "同文"]);
      delta("未完");
      act(() => useTranscript.getState().interruptAll());
      expect(contents().join("")).toContain("未完");
      delta("关闭前");
      act(() => {
        useTranscript.getState().drop(info.id);
        vi.runAllTimers();
      });
      expect(useTranscript.getState().bySession[info.id]).toBeUndefined();
    } finally {
      ids.unmount();
      past.unmount();
      live.unmount();
      unsubscribe();
    }
  });

  it("打开会话遇到瞬时断连保留标签，非瞬时失败才关闭标签", async () => {
    const call = vi.mocked(rpc.call);
    call.mockRejectedValueOnce(new RpcError(ErrorCode.ConnectionClosed, "closed"));
    await expect(openSession(info.id)).rejects.toThrow("closed");
    expect(useTabs.getState().open).toContain(info.id);

    call.mockRejectedValueOnce(new RpcError(ErrorCode.SessionNotFound, "missing"));
    await expect(openSession(info.id)).rejects.toThrow("missing");
    expect(useTabs.getState().open).not.toContain(info.id);
  });
});

it("上下文事件合并重读：在途期间的多次事件只补读一次，流式文本不触发", async () => {
  useTranscript.getState().ensureView(info);
  startViewReads(info.id);
  const reads: Array<(value: unknown) => void> = [];
  const call = vi.mocked(rpc.call);
  call.mockImplementation(
    (method) => new Promise((resolve) => method === "session/context" && reads.push(resolve)),
  );
  const contextCalls = () => call.mock.calls.filter(([method]) => method === "session/context");
  const usage = { context_window: 100, total_tokens: 10, sections: [] };
  try {
    delta("x");
    expect(contextCalls()).toHaveLength(0);
    send({
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "usage", usage: { input_tokens: 1, output_tokens: 1 } },
    });
    send({ type: "plan_mode_changed", active: true });
    send({ type: "autonomy_changed", autonomy: "default" });
    expect(contextCalls()).toHaveLength(1);
    reads[0](usage);
    await vi.waitFor(() => expect(contextCalls()).toHaveLength(2));
    reads[1]({ ...usage, total_tokens: 20 });
    await vi.waitFor(() =>
      expect(useTranscript.getState().bySession[info.id].context?.total_tokens).toBe(20),
    );
    expect(contextCalls()).toHaveLength(2);
  } finally {
    cancelViewReads(info.id);
    call.mockReset();
  }
});

it("后台会话停止后标记未读，当前查看会话不标未读，切回打开后清除", async () => {
  const finished: SessionUpdate = {
    type: "prompt_finished",
    prompt_id: "p",
    message: { role: "Assistant", content: [] },
    finish_reason: "Stop",
    usage: { input_tokens: 0, output_tokens: 0 },
  };
  useTranscript.getState().ensureView(info);

  // 当前正停留在 info 会话，工作结束不标未读。
  useTabs.setState({ open: [info.id, "other"], active: info.id });
  send({ type: "prompt_started", prompt_id: "p", model: "m", at_ms: 1 });
  send(finished);
  expect(useSessionMeta.getState().unread[info.id]).toBeUndefined();

  // 切走看其他会话时工作结束，标为未读；点击打开后清除。
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/attach") {
      return {
        subscription_id: "test-sub",
        epoch: 1,
        seq: testSeq - 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: info,
            read_only: false,
            history: { session: info, entries: [], has_more: false },
          },
        },
      };
    }
    return { jobs: [], plugins: [], sessions: [] };
  });
  useTabs.setState({ open: [info.id, "other"], active: "other" });
  send({ type: "prompt_started", prompt_id: "p2", model: "m", at_ms: 2 });
  send(finished);
  expect(useSessionMeta.getState().unread[info.id]).toBe(true);
  await openSession(info.id);
  expect(useSessionMeta.getState().unread[info.id]).toBeUndefined();

  // 停在 Image Playground 路由时即使 active 仍是该会话，停止后也标为未读。
  window.history.pushState(null, "", "/image-playground");
  try {
    send({ type: "prompt_started", prompt_id: "p3", model: "m", at_ms: 3 });
    send(finished);
    expect(useSessionMeta.getState().unread[info.id]).toBe(true);
    // 重新开始工作时清除旧未读。
    send({ type: "prompt_started", prompt_id: "p4", model: "m", at_ms: 4 });
    expect(useSessionMeta.getState().unread[info.id]).toBeUndefined();
  } finally {
    window.history.pushState(null, "", "/");
  }
});

it("嵌套子工具起止事件按帧合批提交，且不触发 session/context 刷新", () => {
  vi.useFakeTimers();
  const contextCalls = vi.mocked(rpc.call).mockImplementation(async () => ({}) as never);
  contextCalls.mockClear();
  useTranscript.getState().ensureView(info);
  send({
    type: "tool_started",
    prompt_id: "p",
    tool_call_id: "exec-1",
    name: "execute",
    arguments: '{"description":"batch reads"}',
  });
  const changes = vi.fn();
  const unsubscribe = useTranscript.subscribe(changes);
  try {
    for (let i = 1; i <= 10; i++) {
      send({
        type: "tool_started",
        prompt_id: "p",
        tool_call_id: `exec-1:${i}`,
        parent_tool_call_id: "exec-1",
        name: "read",
        arguments: JSON.stringify({ path: "a.jsonl", query: { format: "jsonl", line: i } }),
      });
      send({
        type: "tool_finished",
        prompt_id: "p",
        tool_call_id: `exec-1:${i}`,
        parent_tool_call_id: "exec-1",
        name: "read",
        arguments: JSON.stringify({ path: "a.jsonl", query: { format: "jsonl", line: i } }),
        status: "completed",
        result: { tool_call_id: `exec-1:${i}`, content: "[]", is_error: false, images: [] },
        duration_ms: 1,
      });
    }
    // 20 条子事件尚未到帧预算，不产生同步渲染风暴。
    expect(changes).not.toHaveBeenCalled();
    vi.advanceTimersByTime(16);
    expect(changes).toHaveBeenCalledTimes(1);
    const parent = useTranscript
      .getState()
      .bySession[info.id]?.blocks.find((b) => b.kind === "tool" && b.toolCallId === "exec-1");
    expect(parent?.kind === "tool" ? parent.children.length : 0).toBe(10);
    // 嵌套子调用结束不触发 session/context。
    expect(contextCalls.mock.calls.some(([method]) => method === "session/context")).toBe(false);
    // 父 execute 结束立即冲刷并刷新上下文。
    send({
      type: "tool_finished",
      prompt_id: "p",
      tool_call_id: "exec-1",
      name: "execute",
      arguments: '{"description":"batch reads"}',
      status: "completed",
      result: { tool_call_id: "exec-1", content: "ok", is_error: false, images: [] },
      duration_ms: 20,
    });
    expect(contextCalls.mock.calls.some(([method]) => method === "session/context")).toBe(true);
  } finally {
    unsubscribe();
    vi.useRealTimers();
  }
});

it("60 次 assistant_delta 冲刷仅更新 streamBySession，metaBySession 引用全程保持不变，元数据事件即时生效", () => {
  vi.useFakeTimers();
  vi.mocked(rpc.call).mockImplementation(async () => ({}) as never);
  useTranscript.getState().ensureView(info);
  send({ type: "prompt_started", prompt_id: "p-stream", model: "m", at_ms: 100 });

  const initialMetaMap = useTranscript.getState().metaBySession;
  const initialSessionMeta = initialMetaMap[info.id];
  expect(initialSessionMeta).toBeDefined();
  expect(initialSessionMeta?.running).toBe(true);

  let streamUpdates = 0;
  let lastStream = useTranscript.getState().streamBySession[info.id];

  try {
    for (let i = 0; i < 60; i++) {
      send({
        type: "assistant_delta",
        prompt_id: "p-stream",
        delta:
          i < 10 ? { type: "reasoning", delta: `r${i}` } : { type: "text", delta: `t${i - 10} ` },
      });
      vi.advanceTimersByTime(16);

      const state = useTranscript.getState();
      expect(state.metaBySession).toBe(initialMetaMap);
      expect(state.metaBySession[info.id]).toBe(initialSessionMeta);
      expect(state.streamBySession[info.id]).not.toBe(lastStream);
      lastStream = state.streamBySession[info.id];
      streamUpdates++;
    }

    expect(streamUpdates).toBe(60);
    const textBlock = useTranscript
      .getState()
      .streamBySession[info.id]?.blocks.find((block) => block.kind === "text");
    expect(textBlock?.kind === "text" ? textBlock.text : "").toContain("t49 ");

    // 标题变更、新计划、工具 diff 与 prompt_finished 均立即刷新 metaBySession。
    send({ type: "title_changed", title: "重命名标题" });
    expect(useTranscript.getState().metaBySession).not.toBe(initialMetaMap);
    expect(useTranscript.getState().metaBySession[info.id]?.info.title).toBe("重命名标题");

    send({
      type: "plan_submitted",
      plan: {
        plan_id: "plan-1",
        title: "实施计划",
        path: "plan.md",
        markdown: "# 实施计划",
        version: 1,
        status: "submitted",
      },
    });
    expect(useTranscript.getState().metaBySession[info.id]?.plans).toHaveLength(1);

    send({
      type: "tool_finished",
      prompt_id: "p-stream",
      tool_call_id: "edit-1",
      name: "edit",
      arguments: "{}",
      status: "completed",
      result: { tool_call_id: "edit-1", content: "ok", is_error: false, images: [] },
      diff: {
        truncated: false,
        files: [
          {
            path: "src/app.ts",
            hunks: [
              {
                old_start: 1,
                new_start: 1,
                lines: [
                  { kind: "insert", text: "b" },
                  { kind: "insert", text: "c" },
                ],
              },
            ],
          },
        ],
      },
      duration_ms: 5,
    });
    expect(useTranscript.getState().metaBySession[info.id]?.diffs).toHaveLength(1);

    send({
      type: "prompt_finished",
      prompt_id: "p-stream",
      message: { role: "Assistant", content: [{ Text: "done" }] },
      finish_reason: "Stop",
      usage: { input_tokens: 10, output_tokens: 5 },
    });
    expect(useTranscript.getState().metaBySession[info.id]?.running).toBe(false);
    expect(useTranscript.getState().streamBySession[info.id]?.live).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it("直接 setState({ ...state, bySession }) 展开旧切片时仍同步 streamBySession 与 metaBySession", () => {
  const view = useTranscript.getState().bySession[info.id];
  expect(view).toBeUndefined();

  useTranscript.getState().ensureView(info);
  const seeded = useTranscript.getState().bySession[info.id];
  expect(seeded).toBeDefined();

  useTranscript.setState((state) => ({
    ...state,
    bySession: {
      ...state.bySession,
      [info.id]: { ...seeded, info: { ...seeded.info, title: "展开写入标题" } },
    },
  }));
  expect(useTranscript.getState().metaBySession[info.id]?.info.title).toBe("展开写入标题");

  useTranscript.setState((state) => {
    const bySession = { ...state.bySession };
    delete bySession[info.id];
    return { ...state, bySession };
  });
  expect(useTranscript.getState().metaBySession[info.id]).toBeUndefined();
  expect(useTranscript.getState().streamBySession[info.id]).toBeUndefined();
});

it("窗口失焦时增量合批降频至 250ms、重获焦点立即冲刷，且稳态文本/思考快路径同步工件标题", () => {
  vi.useFakeTimers();
  useTranscript.getState().ensureView(info);
  send({ type: "prompt_started", prompt_id: "p-bg", model: "m", at_ms: 100 });
  // 首块先通过常规路径创建，随后稳态追加命中零 Immer 快路径。
  send({ type: "assistant_delta", prompt_id: "p-bg", delta: { type: "text", delta: "开头 " } });
  vi.advanceTimersByTime(16);

  const initialMeta = useTranscript.getState().metaBySession;
  try {
    window.dispatchEvent(new Event("blur"));
    send({
      type: "assistant_delta",
      prompt_id: "p-bg",
      delta: { type: "text", delta: "后台[设计图](artifact://artifacts/spec.md)" },
    });

    // 16ms 与 200ms 都不触发冲刷（降频为 250ms）。
    vi.advanceTimersByTime(16);
    const midBlock = useTranscript
      .getState()
      .bySession[info.id]?.blocks.find((b) => b.kind === "text");
    expect(midBlock?.kind === "text" ? midBlock.text : "").toBe("开头 ");

    vi.advanceTimersByTime(184);
    const stillMid = useTranscript
      .getState()
      .bySession[info.id]?.blocks.find((b) => b.kind === "text");
    expect(stillMid?.kind === "text" ? stillMid.text : "").toBe("开头 ");

    // 切回前台焦点时立即冲刷缓冲增量，不等剩余定时器。
    window.dispatchEvent(new Event("focus"));
    const state = useTranscript.getState();
    const flushed = state.bySession[info.id]?.blocks.find((b) => b.kind === "text");
    expect(flushed?.kind === "text" ? flushed.text : "").toBe(
      "开头 后台[设计图](artifact://artifacts/spec.md)",
    );
    expect(state.metaBySession).toBe(initialMeta);
    expect(state.artifactTitles[info.id]?.["artifact://artifacts/spec.md"]?.linkLabel).toBe(
      "设计图",
    );
  } finally {
    window.dispatchEvent(new Event("focus"));
    vi.useRealTimers();
  }
});

it("tool_preview 纳入同块覆盖合批、失焦 250ms 降频并命中零 Immer 快路径", () => {
  vi.useFakeTimers();
  useTranscript.getState().ensureView(info);
  send({ type: "prompt_started", prompt_id: "p-prev", model: "m", at_ms: 100 });
  // 首帧创建预览块（常规路径建索引）。
  send({
    type: "tool_preview",
    prompt_id: "p-prev",
    preview_id: "pv-1",
    name: "write",
    preview: { target: "a.ts", summary: "", body: "line1", language: null, truncated: false },
  });
  vi.advanceTimersByTime(16);

  const initialMeta = useTranscript.getState().metaBySession;
  let storeUpdates = 0;
  const unsub = useTranscript.subscribe(() => {
    storeUpdates += 1;
  });

  try {
    window.dispatchEvent(new Event("blur"));
    // 失焦窗口内连续 5 帧同一 preview_id 应合并覆盖为最后 1 帧，且 16ms/200ms 不冲刷。
    for (let i = 2; i <= 6; i++) {
      send({
        type: "tool_preview",
        prompt_id: "p-prev",
        preview_id: "pv-1",
        name: "write",
        preview: {
          target: "a.ts",
          summary: "",
          body: `line${i}`,
          language: null,
          truncated: false,
        },
      });
    }
    vi.advanceTimersByTime(200);
    expect(storeUpdates).toBe(0);

    // 恢复聚焦立即一次性冲刷最后 1 帧，且命中零 Immer 快路径保持 metaBySession 引用不变。
    window.dispatchEvent(new Event("focus"));
    expect(storeUpdates).toBe(1);
    const state = useTranscript.getState();
    const block = state.bySession[info.id]?.blocks.find((b) => b.kind === "tool");
    expect(block?.kind === "tool" ? block.preview?.body : "").toBe("line6");
    expect(state.metaBySession).toBe(initialMeta);
  } finally {
    unsub();
    window.dispatchEvent(new Event("focus"));
    vi.useRealTimers();
  }
});
