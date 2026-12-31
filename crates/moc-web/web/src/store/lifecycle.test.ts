import { afterEach, expect, it, vi } from "vitest";
import type {
  ConfigGetResult,
  SessionInfo,
  SessionPermission,
  SkillsCompactResult,
} from "@/protocol/types";

const prefsMock = vi.hoisted(() => {
  type State = {
    workspaces: string[];
    permission: SessionPermission;
    workCollapse: "never" | "previous" | "all";
    set: (
      patch: Partial<{
        workspaces: string[];
        permission: SessionPermission;
        workCollapse: "never" | "previous" | "all";
      }>,
    ) => void;
  };
  const listeners = new Set<(state: State, prev: State) => void>();
  const update = (
    patch: Partial<{
      workspaces: string[];
      permission: SessionPermission;
      workCollapse: "never" | "previous" | "all";
    }>,
  ) => {
    const prev = { ...state };
    Object.assign(state, patch);
    for (const listener of listeners) listener(state, prev);
  };
  const state: State = {
    workspaces: [],
    permission: "full",
    workCollapse: "previous",
    set: vi.fn(update),
  };
  return { state, listeners, update };
});

vi.mock("@/protocol/client", () => ({
  rpc: { on: vi.fn(), onRequest: vi.fn(), call: vi.fn() },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));
vi.mock("./prefs", () => ({
  usePrefs: {
    getState: () => prefsMock.state,
    subscribe: (
      listener: (state: typeof prefsMock.state, prev: typeof prefsMock.state) => void,
    ) => {
      prefsMock.listeners.add(listener);
      return () => prefsMock.listeners.delete(listener);
    },
  },
}));

import { clientListeners, rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { RpcClient } from "@/protocol/rpc";
import { runBash, sendPrompt } from "./actions";
import { toInput, useComposer } from "./composer";
import { useConnection } from "./connection";
import { readHistoryView } from "./history-view";
import {
  applySkillsSnapshot,
  compactSkills,
  createQuickSession,
  forkSession,
  openSession,
  redo,
  rewind,
  setDraftCwd,
  setSessionModel,
  setSessionPermission,
  syncEntryIds,
} from "./lifecycle";
import { useMcp } from "./mcp";
import {
  permissionOptions as fetchPermissions,
  invalidatePermissions,
  usePermissions,
} from "./permissions";
import { attachQueue } from "./queue";
import { RECENT_WORKSPACES_KEY, SESSION_ORDER_KEY, useSessionMeta } from "./session-meta";
import { allSessions, groupWorkspaces, useSessions } from "./sessions";
import { resetSubscriptionsForTest } from "./subscriptions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";
import { useUi } from "./ui";

const config: ConfigGetResult = {
  models: [],
  agents: [],
  cwd: "/tmp",
  default_model: "p/recent:high",
};

const previous: SessionInfo = {
  id: "old",
  title: "旧会话",
  model: "p/old:low",
  cwd: "/tmp",
  engine: "standard",
  autonomy: "default",
  permission: "full",
  plan_active: true,
  fast_mode: false,
  engine_locked: false,
  created_at_ms: 0,
  updated_at_ms: 0,
};

afterEach(() => {
  invalidatePermissions();
  resetSubscriptionsForTest();
  useSessions.setState({ list: [], extra: {}, draftSession: null, statuses: {} });
  useSessionMeta.setState({ orderByCwd: {}, todoOrderByCwd: {}, recentWorkspaces: [] });
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  useTabs.setState({ active: null, open: [] });
  useTranscript.setState({ bySession: {} });
  useComposer.setState({ drafts: {}, pending: {} });
  useConnection.setState({ config: null, status: "offline", everOnline: false });
  useMcp.setState({ byCwd: {}, reconnecting: {} });
  useUi.setState({ skillsWorking: null });
  prefsMock.state.workspaces = [];
  prefsMock.state.permission = "full";
  vi.clearAllMocks();
  vi.mocked(prefsMock.state.set).mockImplementation(prefsMock.update);
});

it("预取保留可见请求的并发位置，已排队的落点复用原请求", async () => {
  const id = "priority";
  const store = useTranscript.getState();
  store.ensureView({ ...previous, id });
  const gate = Promise.withResolvers<void>();
  const loaded: number[] = [];
  vi.mocked(rpc.call).mockImplementation(async (_, params) => {
    loaded.push((params as { target: { offset: number } }).target.offset);
    await gate.promise;
    return { type: "view", payload: { kind: "turns", entries: [], chat: {} } };
  });
  const interest = new AbortController();
  const read = (offset: number, prefetch: boolean, signal = interest.signal) =>
    readHistoryView(id, { kind: "turns", before_id: "tail", offset, count: 4 }, signal, prefetch);
  const pages = [0, 4, 8, 12].map((offset) => read(offset, true));
  try {
    expect(loaded).toEqual([0, 4]);
    const left = new AbortController();
    const stale = read(80, true, left.signal);
    left.abort();
    pages.push(read(12, false), read(80, false));
    await expect(stale).rejects.toMatchObject({ name: "AbortError" });
    expect(loaded.slice(2).sort((a, b) => a - b)).toEqual([12, 80]);
  } finally {
    gate.resolve();
    await Promise.all(pages);
    store.drop(id);
  }
  expect(loaded.filter((offset) => offset === 12)).toHaveLength(1);
});

it("连续发送后按持久用户 ID 将旧轮次移出实时数组，保留末轮和本地便签", async () => {
  const store = useTranscript.getState();
  store.ensureView(previous);
  store.mutate(previous.id, (view) => {
    view.blocks = Array.from({ length: 9 }, (_, index) => ({
      kind: "user",
      id: `live-${index}`,
      text: `提问 ${index}`,
      atMs: index,
      entryId: `user-${index}`,
      images: [],
    }));
    view.blocks.unshift({ kind: "note", id: "local", tone: "info", text: "本地", atMs: 0 });
  });
  vi.mocked(rpc.call).mockResolvedValueOnce({
    type: "page",
    page: {
      entries: Array.from({ length: 4 }, (_, i) => ({
        id: `user-${i + 5}`,
        at_ms: i + 5,
        message: { role: "User", content: [{ Text: `提问 ${i + 5}` }] },
      })),
      has_more: true,
      chat: { earlier_turns: 5 },
    },
  });
  await syncEntryIds(previous.id);
  const view = useTranscript.getState().bySession[previous.id];
  expect(view.historyWindow).toEqual({ count: 5, beforeId: "user-5" });
  expect(view.blocks.map((block) => block.id)).toEqual([
    "local",
    "live-5",
    "live-6",
    "live-7",
    "live-8",
  ]);
});

it("新草稿默认使用 MocProject，并保留活动会话和手动工作区优先级", () => {
  useConnection.setState({
    config: { ...config, default_workspace: "/home/user/MocProject" },
  });
  expect(createQuickSession().cwd).toBe("/home/user/MocProject");

  prefsMock.state.workspaces = ["/workspace/saved"];
  expect(createQuickSession().cwd).toBe("/workspace/saved");

  useTranscript.getState().ensureView(previous);
  useTabs.getState().add(previous.id);
  expect(createQuickSession().cwd).toBe(previous.cwd);
});

function sidebarIds(): string[] {
  const { list, extra } = useSessions.getState();
  const { orderByCwd } = useSessionMeta.getState();
  return groupWorkspaces([...Object.values(extra), ...list], [], "", orderByCwd)[0].sessions.map(
    (session) => session.id,
  );
}

it("侧栏在手动发送时上提会话，自动生成的提示保持原位", async () => {
  const newer = { ...previous, id: "newer", updated_at_ms: 10 };
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/list") return { sessions: [newer, previous] };
    if (method === "session/prompt") return {};
    if (method === "session/history") return { type: "page", page: { entries: [] } };
    throw new Error(`未预期的请求 ${method}`);
  });
  await useSessions.getState().refresh();
  useTranscript.getState().ensureView(previous);

  await sendPrompt(previous.id, [{ type: "text", text: "自动执行计划" }], { automatic: true });
  expect(sidebarIds()).toEqual([newer.id, previous.id]);
  await sendPrompt(previous.id, [{ type: "text", text: "新的手动消息" }]);
  expect(sidebarIds()).toEqual([previous.id, newer.id]);
  expect(useSessionMeta.getState().orderByCwd).toEqual({});

  // 浏览器时钟快于 Core 时，服务端确认的时间仍应替换临时上提时间。
  useSessions.getState().applyStatus({
    session_id: previous.id,
    active_operation_id: "op",
    active_operation_kind: "prompt",
    version: 1,
    state: "running",
  });
  useSessions.getState().applyStatus({
    session_id: previous.id,
    version: 2,
    state: "idle",
    updated_at_ms: 20,
  });
  useSessions.getState().upsert({ ...newer, updated_at_ms: 30 });
  await useSessions.getState().refresh();
  expect(sidebarIds()).toEqual([newer.id, previous.id]);
  expect(allSessions(useSessions.getState()).map((s) => s.updated_at_ms)).toEqual([30, 20]);

  // 浏览器时钟落后时，刚发送的会话也应先上提，不能被已知的服务端时间压住。
  const ahead = { ...newer, updated_at_ms: Date.now() + 60_000 };
  useSessions.getState().upsert(ahead);
  await sendPrompt(previous.id, [{ type: "text", text: "再发一条" }]);
  expect(sidebarIds()).toEqual([previous.id, newer.id]);
});

it("发送在开始前被拒绝，不把临时上提时间当成一次真实更新", async () => {
  const newer = { ...previous, id: "newer", updated_at_ms: 10 };
  useSessions.setState({ list: [newer, previous] });
  const manual = { ids: [newer.id, previous.id], manual: true };
  useSessionMeta.setState({ orderByCwd: { [previous.cwd]: manual } });
  useTranscript.getState().ensureView(previous);
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/prompt") throw new RpcError(ErrorCode.SessionBusy, "busy");
    if (method === "session/list") return { sessions: [newer, previous] };
    return { type: "page", page: { entries: [] } };
  });
  await sendPrompt(previous.id, [{ type: "text", text: "未送达" }]);
  expect(allSessions(useSessions.getState())).toEqual([newer, previous]);
  expect(useSessionMeta.getState().orderByCwd[previous.cwd]).toEqual(manual);
  expect(useTranscript.getState().bySession[previous.id].info.updated_at_ms).toBe(0);
});

const a = { ...previous, id: "a", updated_at_ms: 10 };
const b = { ...previous, id: "b", updated_at_ms: 20 };

it.each(["session/prompt", "session/bash"])("%s 在写入前断线，不留下临时上提", async (method) => {
  useSessions.setState({ list: [b, a] });
  useTranscript.getState().ensureView(a);
  const offline = new RpcClient({ url: "ws://localhost", clientVersion: "test" });
  vi.mocked(rpc.call).mockImplementation((name, params) => {
    if (name === "session/list") {
      return Promise.resolve({ sessions: [a, { ...b, updated_at_ms: 30 }] });
    }
    return offline.call(name, params);
  });
  const params = expect.objectContaining({ session_id: a.id });
  if (method === "session/bash") {
    await runBash(a.id, "pwd", false);
    expect(rpc.call).toHaveBeenCalledWith(method, params);
  } else {
    await sendPrompt(a.id, [{ type: "text", text: "未送达" }]);
    expect(rpc.call).toHaveBeenCalledWith(method, params, false);
  }
  expect.soft(sidebarIds()).toEqual([b.id, a.id]);
  for (const listener of clientListeners.status) listener("offline");
  await useSessions.getState().refresh();
  useSessions.getState().upsert(a);
  expect(allSessions(useSessions.getState()).map((s) => s.updated_at_ms)).toEqual([30, 10]);
  expect(sidebarIds()).toEqual([b.id, a.id]);
});

it("同一会话的两次发送都未写入时，后一次失败不能恢复前一次的临时位置", async () => {
  useSessions.setState({ list: [b, a] });
  useTranscript.getState().ensureView(a);
  const offline = new RpcClient({ url: "ws://localhost", clientVersion: "test" });
  vi.mocked(rpc.call).mockImplementation((name, params) => offline.call(name, params));
  await Promise.all([
    sendPrompt(a.id, [{ type: "text", text: "未送达" }]),
    runBash(a.id, "pwd", false),
  ]);
  expect(allSessions(useSessions.getState())).toEqual([b, a]);
});

it.each(["session/prompt", "session/bash"])(
  "%s 返回后，新的空闲列表确认时间未变，不能永久保留浏览器时间",
  async (method) => {
    useSessions.setState({ list: [b, a] });
    useTranscript.getState().ensureView(a);
    const sent = Promise.withResolvers<void>();
    const reply = Promise.withResolvers<unknown>();
    vi.mocked(rpc.call).mockImplementation(async (name) => {
      if (name === method) {
        sent.resolve();
        return reply.promise;
      }
      if (name === "session/history") return { type: "page", page: { entries: [] } };
      return {
        sessions: [a, { ...b, updated_at_ms: 30 }],
        statuses: [{ session_id: a.id, version: 1, state: "idle", updated_at_ms: 10 }],
      };
    });
    const sending =
      method === "session/bash"
        ? runBash(a.id, "pwd", false)
        : sendPrompt(a.id, [{ type: "text", text: "发送" }]);
    await sent.promise;
    await useSessions.getState().refresh();
    expect(sidebarIds()).toEqual([a.id, b.id]);
    reply.resolve({});
    await sending;
    await useSessions.getState().refresh();
    expect(sidebarIds()).toEqual([b.id, a.id]);
    expect(allSessions(useSessions.getState())[1].updated_at_ms).toBe(10);
  },
);

it("发送前请求的列表只更新历史时间，不能替在途消息确认手动顺序", async () => {
  useSessions.setState({ list: [b, a] });
  const manual = { manual: true, ids: [b.id, a.id] };
  useSessionMeta.setState({ orderByCwd: { [a.cwd]: manual } });
  const updated = { ...a, updated_at_ms: 15 };
  vi.mocked(rpc.call).mockResolvedValueOnce({ sessions: [b, updated] });
  const stale = useSessions.getState().refresh();
  const settleSend = useSessions.getState().bumpSession(a.id);
  await stale;
  expect(sidebarIds()).toEqual([a.id, b.id]);
  expect(useSessionMeta.getState().orderByCwd[a.cwd]).toEqual(manual);
  settleSend?.("failed");
  expect(allSessions(useSessions.getState())).toEqual([b, updated]);
  expect(sidebarIds()).toEqual([b.id, a.id]);
});

it("同一连接的旧列表不能撤销发送，重连快照只撤回没有活动的临时位置", async () => {
  useSessions.setState({ list: [b, a] });
  const sessions = useSessions.getState();
  vi.mocked(rpc.call).mockResolvedValueOnce({ sessions: [a, { ...b, updated_at_ms: 30 }] });
  const stale = sessions.refresh();
  sessions.bumpSession(a.id);
  await stale;
  expect(sidebarIds()).toEqual([a.id, b.id]);
  // 旧连接的运行摘要可能晚于新连接的 attach 才被列表刷新替换。
  sessions.applyStatus({ session_id: a.id, version: 1, state: "running" });
  for (const listener of clientListeners.status) listener("offline");
  vi.mocked(rpc.call).mockResolvedValueOnce({ sessions: [b, a] });
  const reconnectList = sessions.refresh();
  sessions.upsert(a, true);
  // 重连时列表和 attach 并发，较早请求的列表不能撤销新快照里仍在运行的发送。
  await reconnectList;
  expect(sidebarIds()).toEqual([a.id, b.id]);
  sessions.upsert(a, false);
  expect(sidebarIds()).toEqual([b.id, a.id]);
  expect(allSessions(useSessions.getState())[1]).toEqual(a);
});

it.each([10, 25])(
  "断线丢失回执，重连后按实际活动更新时间戳且不改写手动已读顺序（A=%i）",
  async (at) => {
    useSessions.setState({ list: [b, a] });
    const manual = { manual: true, ids: [b.id, a.id] };
    useSessionMeta.setState({ orderByCwd: { [a.cwd]: manual } });
    const list = Promise.withResolvers<unknown>();
    const sent = Promise.withResolvers<void>();
    const reply = Promise.withResolvers<unknown>();
    vi.mocked(rpc.call).mockImplementation((method) => {
      if (method === "session/list") return list.promise;
      sent.resolve();
      return reply.promise;
    });
    const stale = useSessions.getState().refresh();
    const sending = runBash(a.id, "pwd", false);
    await sent.promise;
    list.resolve({ sessions: [b, a] });
    await stale;
    useSessions.getState().upsert(a);
    expect(sidebarIds()).toEqual([a.id, b.id]);
    // 暂时上提只影响本页，不改写已读区的手动顺序。
    expect.soft(useSessionMeta.getState().orderByCwd[a.cwd]).toEqual(manual);
    for (const listener of clientListeners.status) listener("offline");
    reply.reject(new RpcError(ErrorCode.ConnectionClosed, "断线"));
    await sending;
    // 工作树等局部补丁可能沿用旧视图的时间，不能替代重连后的列表或快照。
    useSessions.getState().patch({ ...a, title: "更新标题" });
    expect.soft(sidebarIds()).toEqual([a.id, b.id]);
    vi.mocked(rpc.call).mockResolvedValueOnce({
      sessions: [
        { ...a, updated_at_ms: at },
        { ...b, updated_at_ms: 30 },
      ],
    });
    await useSessions.getState().refresh();
    expect(sidebarIds()).toEqual([b.id, a.id]);
    expect(useSessionMeta.getState().orderByCwd[a.cwd]).toEqual(manual);
    expect(allSessions(useSessions.getState()).map((s) => s.updated_at_ms)).toEqual([30, at]);
  },
);

it("后续拖动和 Core 已确认的时间均不被迟到的发送失败撤回", async () => {
  useSessions.setState({ list: [b, a] });
  useSessionMeta.setState({ orderByCwd: { [a.cwd]: { manual: true, ids: [b.id, a.id] } } });
  useTranscript.getState().ensureView(a);
  vi.mocked(rpc.call).mockImplementation(async () => {
    useSessionMeta.getState().reorder(a.cwd, sidebarIds(), b.id, a.id, "before");
    useSessions
      .getState()
      .applyStatus({ session_id: a.id, version: 1, state: "idle", updated_at_ms: 40 });
    throw new RpcError(ErrorCode.ConnectionClosed, "断线");
  });
  await sendPrompt(a.id, [{ type: "text", text: "已收到" }]);
  expect(sidebarIds()).toEqual([b.id, a.id]);
  expect(allSessions(useSessions.getState())[0].updated_at_ms).toBe(40);
});

it.each(["推送", "重连列表"])("发送后的拖动优先于%s补到的工作终态", async (source) => {
  useSessions.setState({ list: [b, a] });
  const sessions = useSessions.getState();
  sessions.bumpSession(a.id);
  sessions.applyStatus({
    session_id: a.id,
    version: 1,
    state: "running",
    active_operation_id: "prompt-1",
    active_operation_kind: "prompt",
    updated_at_ms: 25,
  });
  useSessionMeta.getState().reorder(a.cwd, sidebarIds(), b.id, a.id, "before");
  const idle = { session_id: a.id, version: 2, state: "idle", updated_at_ms: 40 } as const;
  if (source === "重连列表") {
    for (const listener of clientListeners.status) listener("offline");
    vi.mocked(rpc.call).mockResolvedValueOnce({ sessions: [b, a], statuses: [idle] });
    await sessions.refresh();
  } else {
    sessions.applyStatus(idle);
  }
  expect(allSessions(useSessions.getState())[0].updated_at_ms).toBe(40);
  expect(sidebarIds()).toEqual([b.id, a.id]);
});

it("回退编辑保留图片及文件引用，重发时仍包含附件", async () => {
  useTranscript.getState().ensureView(previous);
  const source = { Base64: { media_type: "image/png", data: "aW1hZ2U=" } };
  useTranscript.getState().mutate(previous.id, (view) => {
    view.blocks.push({
      kind: "user",
      id: "local-user",
      entryId: "saved-user",
      atMs: 1,
      text: "看看 #1 和 #notes.txt",
      images: [source],
      attachments: [{ path: "/tmp/notes.txt", kind: "file", ref: "#notes.txt" }],
    });
  });
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/rewind") return { session: previous };
    if (method === "session/history") return { type: "page", page: { redo_tip_entry_id: "tip" } };
    throw new Error(`未预期的请求 ${method}`);
  });
  await rewind(previous.id, "saved-user", "看看 #1 和 #notes.txt");
  const draft = useComposer.getState().drafts[previous.id];
  expect(toInput(draft.text, draft.images, draft.files)).toEqual([
    { type: "text", text: "看看 #1 和 #notes.txt" },
    { type: "image", source },
    { type: "file", path: "/tmp/notes.txt", name: "notes.txt" },
  ]);
});

it("历史窗口回退先读原条目，恢复不在实时数组中的图片", async () => {
  useTranscript.getState().ensureView(previous);
  useTranscript.getState().mutate(previous.id, (view) => {
    view.historyWindow = { beforeId: "tail", count: 800 };
  });
  const source = { Url: "https://example.invalid/old-image.png" };
  vi.mocked(rpc.call).mockImplementation(async (method, params) => {
    if (method === "session/rewind") return { session: previous };
    if (method === "session/history" && (params as { action: string }).action === "view") {
      return {
        type: "view",
        payload: {
          kind: "entry",
          entry: {
            id: "old-user",
            at_ms: 0,
            message: { role: "User", content: [{ Text: "#1" }, { Image: { source } }] },
          },
        },
      };
    }
    if (method === "session/history") return { type: "page", page: {} };
    throw new Error(`未预期的请求 ${method}`);
  });
  await rewind(previous.id, "old-user", "#1");
  expect(useComposer.getState().drafts[previous.id].images[0].source).toEqual(source);
});

const permissionOptions = {
  version: "test-policy",
  default_mode: "full",
  modes: ["full", "yolo", "workspace", "workspace_only"].map((mode) => ({
    mode,
    available: true,
    protections: [],
  })),
};

it("草稿首发不接受服务端以 Full 替换所选的工作区权限", async () => {
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/permission_options") return permissionOptions;
    if (method === "session/new") return previous;
    return {};
  });
  const draft = createQuickSession();
  await setSessionPermission(draft.id, "workspace");
  await sendPrompt(draft.id, [{ type: "text", text: "保留草稿" }]);
  expect(rpc.call).toHaveBeenCalledWith(
    "session/new",
    expect.objectContaining({
      permission: "workspace",
      policy_version: permissionOptions.version,
    }),
  );
  expect(vi.mocked(rpc.call).mock.calls.map(([method]) => method)).not.toContain("session/prompt");
  expect(useSessions.getState().draftSession?.permission).toBe("workspace");
});

it("不可用的默认权限和过期响应不能创建或启动蜂群", async () => {
  const draft = createQuickSession("/project");
  const options = {
    ...permissionOptions,
    default_mode: "workspace_only",
    modes: permissionOptions.modes.map((item) => ({
      ...item,
      available: item.mode !== "workspace_only",
    })),
  };
  vi.mocked(rpc.call).mockResolvedValueOnce(options);
  await sendPrompt(draft.id, [{ type: "text", text: "只保留草稿" }], { swarm: true });
  expect(rpc.call).not.toHaveBeenCalledWith("session/new", expect.anything());
  await setSessionPermission(draft.id, "workspace");
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("stale"));
  await sendPrompt(draft.id, [{ type: "text", text: "明确选择后策略变化" }], { swarm: true });
  expect(rpc.call).toHaveBeenCalledWith(
    "session/new",
    expect.objectContaining({ permission: "workspace", policy_version: options.version }),
  );
  expect(rpc.call).not.toHaveBeenCalledWith("swarm/start", expect.anything());
  expect(vi.mocked(rpc.call).mock.calls.map(([method]) => method)).not.toContain("session/prompt");
  expect(useSessions.getState().draftSession?.permission).toBe("workspace");
});

it("重连前的权限查询不能覆盖新连接的同目录结果", async () => {
  const pending = Promise.withResolvers<typeof permissionOptions>();
  vi.mocked(rpc.call).mockReturnValueOnce(pending.promise);
  const stale = fetchPermissions("draft-session", "/repo");
  invalidatePermissions();
  vi.mocked(rpc.call).mockResolvedValueOnce({ ...permissionOptions, version: "current" });
  await fetchPermissions("draft-session", "/repo");
  pending.resolve(permissionOptions);
  await expect(stale).rejects.toThrow();
  expect(usePermissions.getState().byKey["cwd:/repo"].options?.version).toBe("current");
});
it("首次发送迁移保留图片；纯文本模型暂停队首，不丢图片或跳到下一条", async () => {
  useConnection.setState({
    config: {
      ...config,
      models: [{ id: "p/old", display_name: "纯文本模型", inputs: ["text"] }],
    },
  });
  const draft = createQuickSession();
  const image = {
    id: "image",
    name: "shot.png",
    source: { Url: "https://example.invalid/shot.png" },
  };
  useComposer.getState().restore(draft.id, { text: "#1", images: [image], files: [] });
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/permission_options") return permissionOptions;
    if (method === "session/new") return previous;
    if (method === "session/history")
      return { type: "page", page: { entries: [], has_more: false } };
    if (method === "session/list") return { sessions: [previous] };
    return { jobs: [], plugins: [], agents: [], servers: [] };
  });
  await sendPrompt(draft.id, [{ type: "text", text: "只发送文字" }]);
  expect(useComposer.getState().drafts[draft.id]).toBeUndefined();
  expect(useComposer.getState().drafts[previous.id]).toMatchObject({ text: "#1", images: [image] });
  vi.mocked(rpc.call).mockClear();
  const queue = {
    version: 3,
    paused: "invalid_input" as const,
    items: [
      { item_id: "queued-image", shell: false },
      { item_id: "queued-text", shell: false },
    ],
  };
  vi.mocked(rpc.call).mockResolvedValue({ queue, previews: ["#1", "下一条文字"] });
  attachQueue(previous.id, queue);
  await vi.waitFor(() =>
    expect(useComposer.getState().pending[previous.id].map((p) => p.text)).toEqual([
      "#1",
      "下一条文字",
    ]),
  );
  expect(vi.mocked(rpc.call).mock.calls.map(([method]) => method)).toEqual(["session/queue"]);
  expect(useComposer.getState().drafts[previous.id].images).toEqual([image]);
});

it("打开旧会话后新建草稿仍使用 core 的最近模型", () => {
  useConnection.setState({ config });
  useTranscript.getState().ensureView(previous);
  useTabs.getState().add(previous.id);
  const draft = createQuickSession();
  expect(draft.model).toBe("p/recent:high");
  expect(draft.plan_active).toBe(false);
  expect(useSessions.getState().draftSession?.model).toBeUndefined();
  useConnection.setState({ config: { ...config, default_model: "p/tui:off" } });
  expect(useTranscript.getState().bySession[draft.id].info.model).toBe("p/tui:off");
  expect(rpc.call).not.toHaveBeenCalled();
});

it("草稿主动选择模型经 core 保存，后续配置刷新不覆盖草稿选择", async () => {
  useConnection.setState({ config });
  createQuickSession();
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "config/manage") return { kind: "updated", data: "p/chosen:high" };
    return { ...config, default_model: "p/chosen:high" };
  });
  await setSessionModel("draft-session", "p/chosen");
  expect(rpc.call).toHaveBeenCalledWith("config/manage", {
    action: "select_model",
    cwd: "/tmp",
    selector: "p/chosen",
  });
  expect(useSessions.getState().draftSession?.model).toBe("p/chosen:high");
  useConnection.setState({ config: { ...config, default_model: "p/tui:off" } });
  expect(useTranscript.getState().bySession["draft-session"].info.model).toBe("p/chosen:high");
});

it("草稿模型保存失败不改变选择", async () => {
  useConnection.setState({ config });
  createQuickSession();
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("无效模型"));
  await expect(setSessionModel("draft-session", "p/missing")).rejects.toThrow("无效模型");
  expect(useSessions.getState().draftSession?.model).toBeUndefined();
  expect(useTranscript.getState().bySession["draft-session"].info.model).toBe(config.default_model);
});

it("草稿技能状态原位更新，结束后保留且后续失败不覆盖先前结果", async () => {
  useConnection.setState({ config });
  const draft = createQuickSession();
  const deferred = Promise.withResolvers<SkillsCompactResult>();
  vi.mocked(rpc.call).mockReturnValue(deferred.promise);
  const running = compactSkills(draft.id, "missing");
  const first = useTranscript.getState().bySession[draft.id].blocks[0];
  expect(useUi.getState().skillsWorking).toBe(draft.id);
  applySkillsSnapshot({
    operation_id: "skills_op_1",
    session_id: draft.id,
    action: "missing",
    phase: "generating",
    completed: 7,
    total: 39,
    skipped: 2,
  });
  expect(useTranscript.getState().bySession[draft.id].blocks.map((b) => b.id)).toEqual([first.id]);
  deferred.resolve({
    compressed: 39,
    skipped: 2,
    removed: 0,
    tokens_before: 3920,
    tokens_after: 900,
    message: "3920 → 900 tokens",
    warnings: [],
  });
  await running;
  const finished = useTranscript.getState().bySession[draft.id].blocks[0];
  expect(finished).not.toBe(first);
  expect(finished).toMatchObject({
    id: first.id,
    kind: "note",
    command: "/compact-skills",
    tone: "info",
    loading: false,
    body: {
      kind: "skills-compact",
      data: { phase: "done" },
    },
  });
  expect(useUi.getState().skillsWorking).toBeNull();
  vi.mocked(rpc.call).mockRejectedValueOnce(new Error("upstream failure"));
  await compactSkills(draft.id, "force");
  const blocks = useTranscript.getState().bySession[draft.id].blocks;
  expect(blocks).toHaveLength(2);
  expect(blocks[0]).toEqual(finished);
  expect(blocks[1]).toMatchObject({
    kind: "note",
    command: "/compact-skills force",
    tone: "error",
    loading: false,
  });
  expect(rpc.call).not.toHaveBeenCalledWith("session/new", expect.anything());
  expect(vi.mocked(rpc.call).mock.calls.map(([method]) => method)).not.toContain("session/prompt");
  expect(useTabs.getState().active).toBe(draft.id);
});

it("切换已有会话的权限不影响其他工作区新会话的首发", async () => {
  useTranscript.getState().ensureView(previous);
  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/permission_options") return permissionOptions;
    if (method === "session/set_permission") return { ...previous, permission: "workspace" };
    if (method === "session/new") return { ...previous, id: "new", cwd: "/other" };
    return { jobs: [], plugins: [], agents: [], servers: [] };
  });
  await setSessionPermission(previous.id, "workspace");
  expect(useTranscript.getState().bySession[previous.id].info.permission).toBe("workspace");
  await setSessionPermission(previous.id, "workspace", true);

  const draft = createQuickSession("/other");
  // 旧版 web.toml 在草稿创建后才读回，也不能覆盖该目录的配置。
  prefsMock.update({ permission: "workspace" });
  await sendPrompt(draft.id, [{ type: "text", text: "新会话" }]);
  expect(rpc.call).toHaveBeenCalledWith("session/permission_options", { cwd: "/other" });
  expect(rpc.call).toHaveBeenCalledWith(
    "session/new",
    expect.objectContaining({ cwd: "/other", permission: "full", policy_version: "test-policy" }),
  );
  expect(prefsMock.state.set).not.toHaveBeenCalled();
  expect(useTranscript.getState().bySession[previous.id].info.permission).toBe("workspace");
});

it("草稿的手动权限只在本次有效，新建和切换目录都使用目标项目默认值", async () => {
  prefsMock.update({ permission: "workspace" });
  const draft = createQuickSession("/repo");
  vi.mocked(rpc.call).mockResolvedValueOnce(permissionOptions);
  await setSessionPermission(draft.id, "yolo");
  setDraftCwd("/repo");
  expect(useSessions.getState().draftSession?.permission).toBe("yolo");
  createQuickSession("/repo");
  expect(useSessions.getState().draftSession?.permission).toBeUndefined();
  await setSessionPermission(draft.id, "workspace_only");
  setDraftCwd("/project");
  expect(useSessions.getState().draftSession?.permission).toBeUndefined();
  expect(useTranscript.getState().bySession[draft.id].info.permission).toBeUndefined();
  expect(prefsMock.state.set).not.toHaveBeenCalled();

  vi.mocked(rpc.call).mockImplementation(async (method) => {
    if (method === "session/permission_options") {
      return { ...permissionOptions, default_mode: "workspace_only" };
    }
    if (method === "session/new") {
      return { ...previous, cwd: "/project", permission: "workspace_only" };
    }
    return { jobs: [], plugins: [], agents: [], servers: [] };
  });
  await sendPrompt(draft.id, [{ type: "text", text: "按项目配置启动" }]);
  expect(rpc.call).toHaveBeenCalledWith(
    "session/new",
    expect.objectContaining({ cwd: "/project", permission: "workspace_only" }),
  );
});

it("回退首条消息隐藏空会话，重发后立即重新出现在侧栏且不受旧刷新覆盖", async () => {
  const rewoundInfo: SessionInfo = { ...previous, title: "New session", updated_at_ms: 10 };
  useSessions.setState({ list: [previous], extra: {}, draftSession: null });
  useTabs.setState({ open: [previous.id], active: previous.id });
  useTranscript.getState().ensureView(previous);
  useTranscript.getState().mutate(previous.id, (view) => {
    view.blocks.push({
      kind: "user",
      id: "local-user",
      entryId: "first-user",
      atMs: 1,
      text: "第一条",
      images: [],
    });
  });

  const staleRefresh = Promise.withResolvers<{ sessions: SessionInfo[] }>();
  const promptDeferred = Promise.withResolvers<Record<string, never>>();
  const afterRefresh = Promise.withResolvers<{ sessions: SessionInfo[] }>();
  let listCalls = 0;

  vi.mocked(rpc.call).mockImplementation((method) => {
    if (method === "session/rewind") return Promise.resolve({ session: rewoundInfo });
    if (method === "session/attach") {
      return Promise.resolve({
        subscription_id: "sub_rewind",
        epoch: 1,
        seq: 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: rewoundInfo,
            read_only: false,
            history: { session: rewoundInfo, entries: [], has_more: false },
          },
        },
      });
    }
    if (method === "session/history") {
      return Promise.resolve({
        type: "page",
        page: { session: rewoundInfo, entries: [], has_more: false, redo_tip_entry_id: "tip" },
      });
    }
    if (method === "session/list") {
      listCalls += 1;
      return listCalls === 1 ? staleRefresh.promise : afterRefresh.promise;
    }
    if (method === "session/permission_options") return Promise.resolve(permissionOptions);
    if (method === "session/set_permission") {
      return Promise.resolve({ ...rewoundInfo, permission: "workspace" });
    }
    if (method === "session/prompt") return promptDeferred.promise;
    return Promise.resolve({ jobs: [], plugins: [], agents: [], servers: [] });
  });

  const redoId = await rewind(previous.id, "first-user", "第一条");
  expect(redoId).toBe("tip");
  // 首条消息回退后会话为空：立即从侧栏隐藏。
  expect(allSessions(useSessions.getState())).toEqual([]);

  // 空会话上切换权限只更新视图配置，不把空会话重新插进侧栏。
  await setSessionPermission(previous.id, "workspace");
  expect(allSessions(useSessions.getState())).toEqual([]);
  expect(useTranscript.getState().bySession[previous.id].info.permission).toBe("workspace");

  // 点击发送后：即便 prompt 仍在执行且回退触发的旧 session/list 尚未返回，会话立即出现在侧栏。
  const sending = sendPrompt(previous.id, [{ type: "text", text: "改后的第一条" }]);
  await vi.waitFor(() =>
    expect(allSessions(useSessions.getState()).map((s) => s.id)).toEqual([previous.id]),
  );
  expect(useSessions.getState().extra[previous.id]?.updated_at_ms).toBeGreaterThan(10);

  // 旧的空列表刷新迟到，也不应抹掉刚重发的会话；运行期间收到的标题变更正常生效。
  staleRefresh.resolve({ sessions: [] });
  await Promise.resolve();
  useSessions.getState().patchTitle(previous.id, "改后的第一条");
  expect(allSessions(useSessions.getState())).toMatchObject([
    { id: previous.id, title: "改后的第一条" },
  ]);

  // 提示结束后的刷新把会话从 extra 平滑并入 list，不重复且不丢失。
  const persisted: SessionInfo = {
    ...rewoundInfo,
    permission: "workspace",
    title: "改后的第一条",
    updated_at_ms: Date.now() + 100,
  };
  promptDeferred.resolve({});
  afterRefresh.resolve({ sessions: [persisted] });
  await sending;
  await vi.waitFor(() => expect(useSessions.getState().list).toEqual([persisted]));
  expect(useSessions.getState().extra).toEqual({});
});

it("回退首条消息后撤销前滚会立即把会话恢复到侧栏，且旧列表刷新不覆盖新刷新", async () => {
  const restoredEntry = {
    id: "first-user",
    at_ms: 1,
    message: { role: "User" as const, content: [{ Text: "第一条" }] },
  };
  useSessions.setState({ list: [], extra: {}, draftSession: null });
  useTabs.setState({ open: [previous.id], active: previous.id });

  const firstList = Promise.withResolvers<{ sessions: SessionInfo[] }>();
  const secondList = Promise.withResolvers<{ sessions: SessionInfo[] }>();
  let listCalls = 0;

  vi.mocked(rpc.call).mockImplementation((method) => {
    if (method === "session/redo") return Promise.resolve({ session: previous });
    if (method === "session/attach") {
      return Promise.resolve({
        subscription_id: "sub_redo",
        epoch: 1,
        seq: 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: previous,
            read_only: false,
            history: { session: previous, entries: [restoredEntry], has_more: false },
          },
        },
      });
    }
    if (method === "session/list") {
      listCalls += 1;
      return listCalls === 1 ? firstList.promise : secondList.promise;
    }
    return Promise.resolve({ jobs: [], plugins: [], agents: [], servers: [] });
  });

  await redo(previous.id, "first-user");
  expect(allSessions(useSessions.getState()).map((s) => s.id)).toEqual([previous.id]);

  // 较新的刷新先返回后，较旧的刷新再返回必须被丢弃。
  const newer = useSessions.getState().refresh();
  secondList.resolve({ sessions: [previous] });
  await newer;
  expect(useSessions.getState().list).toEqual([previous]);

  firstList.resolve({ sessions: [] });
  await Promise.resolve();
  expect(useSessions.getState().list).toEqual([previous]);
});

it("loadSession 从 attach 随附快照一次性填充正文与辅态，不再发起额外辅态 RPC", async () => {
  const calls: string[] = [];
  vi.mocked(rpc.call).mockImplementation(async (method, params) => {
    calls.push(method);
    if (method === "session/attach") {
      expect(params).toMatchObject({ session_id: previous.id, include_side_data: true });
      return {
        subscription_id: "sub_bundled",
        epoch: 1,
        seq: 2,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: previous,
            read_only: false,
            history: {
              session: previous,
              entries: [
                {
                  id: "u1",
                  at_ms: 1,
                  message: { role: "User", content: [{ Text: "你好" }] },
                },
              ],
              has_more: false,
            },
            context_usage: {
              context_window: 128_000,
              total_tokens: 1_234,
              sections: [{ name: "messages", tokens: 1_234 }],
            },
            plugins: [
              {
                name: "broken-plugin",
                source: "project",
                dir: "/tmp/.moc/plugins/broken",
                tools: [],
                commands: [],
                error: "语法错误",
              },
            ],
            mcp_status: {
              cwd: previous.cwd,
              servers: [
                {
                  name: "fs",
                  transport: "stdio",
                  target: "mcp-fs",
                  phase: "connected",
                  tool_count: 3,
                },
              ],
            },
          },
        },
      };
    }
    throw new Error(`不应发起额外 RPC: ${method}`);
  });

  await openSession(previous.id);

  expect(calls).toEqual(["session/attach"]);
  const view = useTranscript.getState().bySession[previous.id];
  expect(view.blocks).toHaveLength(1);
  expect(view.context?.total_tokens).toBe(1_234);
  expect(view.plugins).toHaveLength(1);
  expect(view.pluginNotice).toEqual({
    plugin: "broken-plugin",
    code: "E_PLUGIN_DISABLED",
    message: "语法错误",
  });
  expect(useMcp.getState().byCwd[previous.cwd]?.servers).toHaveLength(1);
});

it("loadSession 先提交快照再后台补齐更早的 Plan 页", async () => {
  const olderPlanGate = Promise.withResolvers<unknown>();
  vi.mocked(rpc.call).mockImplementation((method) => {
    if (method === "session/attach") {
      return Promise.resolve({
        subscription_id: "sub_plans",
        epoch: 1,
        seq: 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: previous,
            read_only: false,
            history: {
              session: previous,
              entries: [
                {
                  id: "u1",
                  at_ms: 1,
                  message: { role: "User", content: [{ Text: "规划" }] },
                },
              ],
              has_more: false,
              plans: [
                {
                  plan_id: "plan-new",
                  title: "最新计划",
                  status: "draft",
                  markdown: "",
                  path: "/tmp/p2.md",
                  version: 1,
                },
              ],
              plans_before: 1,
            },
            context_usage: { context_window: 128_000, total_tokens: 10, sections: [] },
            plugins: [],
            mcp_status: { cwd: previous.cwd, servers: [] },
          },
        },
      });
    }
    if (method === "session/history") {
      return olderPlanGate.promise;
    }
    throw new Error(`未预期 RPC: ${method}`);
  });

  // 即使更早的 plan 分页尚未返回，openSession 也已立即提交快照并完成。
  await openSession(previous.id);
  expect(useTranscript.getState().bySession[previous.id]?.plans.map((p) => p.plan_id)).toEqual([
    "plan-new",
  ]);

  olderPlanGate.resolve({
    type: "page",
    page: {
      session: previous,
      entries: [],
      has_more: false,
      plans: [
        {
          plan_id: "plan-old",
          title: "旧计划",
          status: "approved",
          markdown: "",
          path: "/tmp/p1.md",
          version: 1,
        },
      ],
    },
  });
  await vi.waitFor(() =>
    expect(useTranscript.getState().bySession[previous.id]?.plans.map((p) => p.plan_id)).toEqual([
      "plan-old",
      "plan-new",
    ]),
  );
});

it("冷启动 ready 合并 config/get、并行启动 session/attach 且不盲发 mcp/list", async () => {
  const sessionListGate = Promise.withResolvers<{ sessions: SessionInfo[] }>();
  const configGate = Promise.withResolvers<ConfigGetResult>();
  const calls: string[] = [];
  const fetchSpy = vi
    .spyOn(globalThis, "fetch")
    .mockResolvedValue({ ok: true, json: async () => [] } as Response);

  try {
    useConnection.setState({ status: "online" });
    useTabs.setState({ open: [previous.id], active: previous.id });
    vi.mocked(rpc.call).mockImplementation((method) => {
      calls.push(method);
      if (method === "session/list") return sessionListGate.promise;
      if (method === "config/get") return configGate.promise;
      if (method === "session/attach") {
        return Promise.resolve({
          subscription_id: "sub_cold",
          epoch: 1,
          seq: 1,
          read_only: false,
          snapshot: {
            type: "inline",
            snapshot: {
              session: previous,
              read_only: false,
              history: { session: previous, entries: [], has_more: false },
              context_usage: { context_window: 128_000, total_tokens: 0, sections: [] },
              plugins: [],
              mcp_status: { cwd: previous.cwd, servers: [] },
            },
          },
        });
      }
      throw new Error(`冷启动不应调用 ${method}`);
    });

    for (const listener of clientListeners.ready) {
      listener({} as never);
    }

    // session/list 和 config/get 仍在等待时，session/attach 必须已经并行发出。
    await vi.waitFor(() => expect(calls).toContain("session/attach"));
    expect(calls.filter((m) => m === "config/get")).toHaveLength(1);
    expect(calls).not.toContain("mcp/list");

    sessionListGate.resolve({ sessions: [previous] });
    configGate.resolve(config);
    await vi.waitFor(() => expect(useConnection.getState().config).toEqual(config));
    expect(calls.filter((m) => m === "config/get")).toHaveLength(1);
  } finally {
    fetchSpy.mockRestore();
  }
});

it("refreshConfig({ fresh: true }) 会发起新请求并丢弃晚到的过期 config/get 响应", async () => {
  const firstGate = Promise.withResolvers<ConfigGetResult>();
  const secondGate = Promise.withResolvers<ConfigGetResult>();
  const queue = [firstGate.promise, secondGate.promise];
  vi.mocked(rpc.call).mockImplementation((method) => {
    if (method === "config/get") {
      const next = queue.shift();
      if (!next) throw new Error("unexpected config/get call");
      return next;
    }
    throw new Error(`未预期 RPC: ${method}`);
  });

  const first = useConnection.getState().refreshConfig();
  const second = useConnection.getState().refreshConfig({ fresh: true });
  expect(rpc.call).toHaveBeenCalledTimes(2);

  const freshConfig: ConfigGetResult = { ...config, default_model: "p/fresh:high" };
  secondGate.resolve(freshConfig);
  await second;
  expect(useConnection.getState().config).toEqual(freshConfig);

  firstGate.resolve({ ...config, default_model: "p/stale:low" });
  await first;
  expect(useConnection.getState().config).toEqual(freshConfig);
});

it("forkSession 会调用 session/fork、自动切入新会话并回填 restored_user 到新会话输入框", async () => {
  const forkedInfo: SessionInfo = {
    ...previous,
    id: "forked-1",
    title: "旧会话 (fork)",
    forked_from: previous.id,
    updated_at_ms: 99,
  };
  useSessions.setState({ list: [previous], extra: {}, draftSession: null });
  useTabs.setState({ open: [previous.id], active: previous.id });

  vi.mocked(rpc.call).mockImplementation((method, params) => {
    if (method === "session/fork") {
      expect(params).toEqual({
        session_id: previous.id,
        entry_id: "u-2",
        title: "实验分支",
      });
      return Promise.resolve({
        session: forkedInfo,
        restored_user: {
          id: "u-2",
          at_ms: 20,
          message: {
            role: "User",
            content: [
              { Text: "改写后的提问" },
              {
                Text: '<moc-attachment kind="file" ref="#spec.md" path="/tmp/forked/uploads/spec.md">\n</moc-attachment>',
              },
            ],
          },
        },
      });
    }
    if (method === "session/attach") {
      return Promise.resolve({
        subscription_id: "sub_fork",
        epoch: 1,
        seq: 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: forkedInfo,
            read_only: false,
            history: { session: forkedInfo, entries: [], has_more: false },
          },
        },
      });
    }
    if (method === "session/list") {
      return Promise.resolve({ sessions: [forkedInfo, previous] });
    }
    return Promise.resolve({ jobs: [], plugins: [], agents: [], servers: [] });
  });

  const result = await forkSession(previous.id, { entryId: "u-2", title: "实验分支" });
  expect(result).toEqual(forkedInfo);
  expect(useTabs.getState().active).toBe(forkedInfo.id);
  const draft = useComposer.getState().drafts[forkedInfo.id];
  expect(draft?.text).toBe("改写后的提问");
  expect(draft?.files).toEqual([
    expect.objectContaining({
      name: "spec.md",
      path: "/tmp/forked/uploads/spec.md",
    }),
  ]);
});

it("openSession 在提交快照前并行预热最新轮含中间正文的分页工作段，使渲染首帧同步命中缓存", async () => {
  prefsMock.state.workCollapse = "previous";
  const target: SessionInfo = { ...previous, id: "preload-work-session", updated_at_ms: 50 };
  const work = {
    first_id: "w-1",
    last_id: "ans-1",
    at_ms: 10,
    has_text: true,
    page_starts: [24],
  };
  const requestedOffsets: number[] = [];
  let committedBeforePreload = false;

  vi.mocked(rpc.call).mockImplementation((method, params) => {
    if (method === "session/attach") {
      return Promise.resolve({
        subscription_id: "sub_preload",
        epoch: 1,
        seq: 1,
        read_only: false,
        snapshot: {
          type: "inline",
          snapshot: {
            session: target,
            read_only: false,
            history: {
              session: target,
              entries: [
                {
                  id: "u-1",
                  at_ms: 5,
                  message: { role: "User", content: [{ Text: "实现并提交" }] },
                },
                {
                  id: "ans-1",
                  at_ms: 30,
                  message: { role: "Assistant", content: [{ Text: "已提交" }] },
                  finish_reason: "Stop",
                },
              ],
              has_more: false,
              chat: { folded_work: { "ans-1": work } },
            },
            mcp_status: { cwd: target.cwd, servers: [] },
            plugins: [],
          },
        },
      });
    }
    if (method === "session/history") {
      const req = params as { action: string; target?: { kind: string; offset: number } };
      if (req.action === "view" && req.target?.kind === "work") {
        // 预热发生在 commitAttach 之前，保证视图切入前缓存已就绪。
        if (useTranscript.getState().bySession[target.id]) committedBeforePreload = true;
        requestedOffsets.push(req.target.offset);
        return Promise.resolve({
          type: "view",
          payload: {
            kind: "work",
            entries: [
              {
                id: `w-${req.target.offset}`,
                at_ms: 15 + req.target.offset,
                message: { role: "Assistant", content: [{ Text: `进度 ${req.target.offset}` }] },
              },
            ],
            chat: {},
          },
        });
      }
    }
    return Promise.resolve({ jobs: [], plugins: [], agents: [], servers: [] });
  });

  await openSession(target.id);
  expect(committedBeforePreload).toBe(false);
  expect(requestedOffsets.sort((a, b) => a - b)).toEqual([0, 24]);
  expect(useTranscript.getState().bySession[target.id]).toBeTruthy();

  // 再次读取同一工作页应直接命中前端内存缓存，不再重复发起 RPC。
  const callsBefore = vi.mocked(rpc.call).mock.calls.length;
  const cached = await readHistoryView(target.id, {
    kind: "work",
    first_id: work.first_id,
    last_id: work.last_id,
    offset: 24,
  });
  expect(cached.kind).toBe("work");
  expect(vi.mocked(rpc.call).mock.calls.length).toBe(callsBefore);
});
