import { afterEach, expect, it, vi } from "vitest";
import { clientListeners, rpc } from "@/protocol/client";
import type { WebSessionMetaDocument, WebSessionMetaPatchParams } from "@/protocol/types";
import {
  flushSessionMetaSync,
  RECENT_WORKSPACES_KEY,
  resetSessionMetaSyncForTest,
  SESSION_DISMISSED_OUTCOME_KEY,
  SESSION_ORDER_KEY,
  SESSION_TODO_KEY,
  SESSION_UNREAD_KEY,
  useSessionMeta,
  WORKSPACE_ORDER_KEY,
  waitForSessionMeta,
} from "./session-meta";

function makeDoc(
  state: WebSessionMetaDocument["state"] = {},
  overrides: Partial<Omit<WebSessionMetaDocument, "state">> = {},
): WebSessionMetaDocument {
  return {
    revision: overrides.revision ?? "rev-1",
    exists: overrides.exists ?? true,
    state,
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  localStorage.removeItem(SESSION_UNREAD_KEY);
  localStorage.removeItem(SESSION_TODO_KEY);
  localStorage.removeItem(SESSION_DISMISSED_OUTCOME_KEY);
  localStorage.removeItem(WORKSPACE_ORDER_KEY);
  resetSessionMetaSyncForTest();
  useSessionMeta.setState({
    orderByCwd: {},
    todoOrderByCwd: {},
    unread: {},
    todos: {},
    dismissedAlerts: {},
    workspaceOrder: [],
    recentWorkspaces: [],
  });
});

it("手动排序与 Todo 排序互相独立，裁剪与并发重排不会丢失新拖入项", async () => {
  const calls: Array<{ method: string; params: unknown }> = [];
  vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    calls.push({ method, params });
    if (method === "web/session_meta") {
      return makeDoc(
        {
          order_by_cwd: { "/repo/a": ["s-1", "s-2", "s-3"], "/repo/b": ["s-4", "s-5"] },
          manual_order_cwds: ["/repo/a"],
          todos: ["t-1", "t-2"],
          recent_workspaces: ["/repo/b", "/repo/a"],
        },
        { revision: "rev-init", exists: true },
      );
    }
    if (method === "web/session_meta_patch") {
      const patch = params as WebSessionMetaPatchParams;
      const todos = ["t-1", "t-2"].filter((id) => patch.set_todos?.[id] !== false);
      const todoOrder = (patch.set_todo_order_by_cwd?.["/repo/b"] ?? []).filter((id) =>
        todos.includes(id),
      );
      return makeDoc(
        {
          order_by_cwd: {
            "/repo/a": patch.set_manual_order_by_cwd?.["/repo/a"] ?? ["s-1", "s-2", "s-3"],
            "/repo/b": ["s-4", "s-5"],
          },
          manual_order_cwds: ["/repo/a"],
          todos,
          ...(todoOrder.length > 1 ? { todo_order_by_cwd: { "/repo/b": todoOrder } } : {}),
          recent_workspaces: ["/repo/b", "/repo/a"],
        },
        { revision: `rev-${calls.length}`, exists: true },
      );
    }
    return {};
  });

  for (const listener of clientListeners.ready) {
    listener({
      protocol_version: "2.0",
      server: { name: "moc", version: "0.0.0" },
    });
  }
  await waitForSessionMeta();

  // 拖动 Todo 仅写入 todo_order_by_cwd，不把所属工作区切为 manual_order_cwds。
  const workspaces = useSessionMeta.getState().recentWorkspaces;
  useSessionMeta.getState().reorderTodos("/repo/b", ["t-1", "t-2"], "t-2", "t-1", "before");
  expect(useSessionMeta.getState().todoOrderByCwd).toEqual({ "/repo/b": ["t-2", "t-1"] });
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/a": { ids: ["s-1", "s-2", "s-3"], manual: true },
    "/repo/b": { ids: ["s-4", "s-5"], manual: false },
  });
  expect(useSessionMeta.getState().recentWorkspaces).toBe(workspaces);

  const before = useSessionMeta.getState();
  await flushSessionMetaSync();
  // Core 回显未改动的顺序时沿用原引用。
  expect(useSessionMeta.getState().orderByCwd["/repo/a"]).toBe(before.orderByCwd["/repo/a"]);
  expect(useSessionMeta.getState().todoOrderByCwd["/repo/b"]).toBe(
    before.todoOrderByCwd["/repo/b"],
  );
  const patches = calls.filter((c) => c.method === "web/session_meta_patch");
  expect(patches).toHaveLength(1);
  expect(patches[0].params).toEqual({
    set_todo_order_by_cwd: { "/repo/b": ["t-2", "t-1"] },
  });

  // 标为 Done 后剩余不足两条 Todo 时自动移除该工作区的 Todo 手动顺序。
  useSessionMeta.getState().markDone("t-2");
  expect(useSessionMeta.getState().todoOrderByCwd).toEqual({});
  await flushSessionMetaSync();

  // 旧会话清理与新会话排序可能落入同一批，较早的存活列表不能裁掉后来拖入的 ID。
  const meta = useSessionMeta.getState();
  meta.prune(
    new Map([
      ["s-1", "/repo/a"],
      ["s-2", "/repo/a"],
    ]),
  );
  meta.reorder("/repo/a", ["new", "s-1", "s-2"], "new", "s-2", "after");
  await flushSessionMetaSync();
  expect(calls.at(-1)?.params).toMatchObject({
    set_manual_order_by_cwd: { "/repo/a": ["s-1", "s-2", "new"] },
    prune_live_cwd_by_id: { new: "/repo/a" },
  });
});

it("已读按维度独立消隐当次一次性提醒，手动标记 Todo 与 Done 合批同步到 Core", async () => {
  const patches: WebSessionMetaPatchParams[] = [];
  vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method === "web/session_meta") {
      return makeDoc({}, { revision: "rev-0", exists: true });
    }
    if (method === "web/session_meta_patch") {
      patches.push(params as WebSessionMetaPatchParams);
      return makeDoc({}, { revision: `rev-${patches.length}`, exists: true });
    }
    return {};
  });
  for (const listener of clientListeners.ready) {
    listener({
      protocol_version: "2.0",
      server: { name: "moc", version: "0.0.0" },
    });
  }
  await waitForSessionMeta();

  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markTodo("s-1", {
    outcome: "outcome:failed:error:op-1",
    outcomeKind: "failed",
    outcomeAtMs: 100,
    swarm: "swarm:paused",
  });

  expect(useSessionMeta.getState().todos["s-1"]).toBe(true);
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toEqual({
    outcome: "outcome:failed:error:op-1",
    outcomeKind: "failed",
    outcomeAtMs: 100,
    swarm: "swarm:paused",
  });

  // 合并新维度时不覆盖已有维度的已读记录
  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markRead("s-1", { plan: "plan:1" });
  expect(useSessionMeta.getState().todos["s-1"]).toBe(true);
  expect(useSessionMeta.getState().unread["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toEqual({
    outcome: "outcome:failed:error:op-1",
    outcomeKind: "failed",
    outcomeAtMs: 100,
    swarm: "swarm:paused",
    plan: "plan:1",
  });

  // 按维度精准清理仅移除指定维度，不影响其余已读维度
  useSessionMeta.getState().clearDismissedAlerts("s-1", { swarm: true });
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toEqual({
    outcome: "outcome:failed:error:op-1",
    outcomeKind: "failed",
    outcomeAtMs: 100,
    plan: "plan:1",
  });

  // 同一合批窗口内多次改动只合并为 1 次 RPC，且 clear 精确撤销先前排队的同维度 merge
  await flushSessionMetaSync();
  expect(patches).toHaveLength(1);
  expect(patches[0]).toEqual({
    set_unread: { "s-1": false },
    set_todos: { "s-1": true },
    merge_dismissed_alerts: {
      "s-1": {
        outcome: "outcome:failed:error:op-1",
        outcome_kind: "failed",
        outcome_at_ms: 100,
        plan: "plan:1",
      },
    },
    clear_dismissed_alerts: {
      "s-1": { swarm: true },
    },
  });

  // 手动标记为 Done 同时清除 Todo 与未读，并记住已确认的提醒指纹
  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markDone("s-1", "outcome:failed:error:op-3");
  expect(useSessionMeta.getState().todos["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().unread["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toEqual({
    outcome: "outcome:failed:error:op-3",
  });

  // 清空剩余维度后移除整条记录
  useSessionMeta.getState().clearDismissedAlerts("s-1");
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toBeUndefined();
});

it("Core 文件尚未存在时一次性迁移旧 localStorage 数据（含旧版中断指纹），成功后清理本地旧键", async () => {
  localStorage.setItem(SESSION_ORDER_KEY, JSON.stringify({ "/repo/b": ["b", "a"] }));
  localStorage.setItem(SESSION_TODO_KEY, JSON.stringify(["s-todo"]));
  localStorage.setItem(
    SESSION_DISMISSED_OUTCOME_KEY,
    JSON.stringify({
      "s-legacy": "outcome:failed:error:op-old",
      "s-swarm-legacy": { swarm: "swarm:interrupted:2:paused" },
    }),
  );
  localStorage.setItem(WORKSPACE_ORDER_KEY, JSON.stringify(["/repo/b", "/repo/a"]));

  const patches: WebSessionMetaPatchParams[] = [];
  vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method === "web/session_meta") {
      return makeDoc({}, { revision: "empty", exists: false });
    }
    if (method === "web/session_meta_patch") {
      const p = params as WebSessionMetaPatchParams;
      patches.push(p);
      return makeDoc(
        {
          todos: ["s-todo"],
          order_by_cwd: { "/repo/b": ["b", "a"] },
          workspace_order: ["/repo/b", "/repo/a"],
          dismissed_alerts: {
            "s-legacy": { outcome: "outcome:failed:error:op-old" },
            "s-swarm-legacy": { swarm: "swarm:interrupted:2" },
          },
        },
        { revision: "migrated-1", exists: true },
      );
    }
    return {};
  });

  for (const listener of clientListeners.ready) {
    listener({
      protocol_version: "2.0",
      server: { name: "moc", version: "0.0.0" },
    });
  }
  await waitForSessionMeta();

  expect(patches).toHaveLength(1);
  expect(patches[0]).toEqual({
    set_order_by_cwd: { "/repo/b": ["b", "a"] },
    set_workspace_order: ["/repo/b", "/repo/a"],
    set_todos: { "s-todo": true },
    merge_dismissed_alerts: {
      "s-legacy": { outcome: "outcome:failed:error:op-old" },
      "s-swarm-legacy": { swarm: "swarm:interrupted:2" },
    },
  });
  expect(useSessionMeta.getState().orderByCwd["/repo/b"]).toEqual({
    ids: ["b", "a"],
    manual: false,
  });
  expect(useSessionMeta.getState().todos["s-todo"]).toBe(true);
  expect(useSessionMeta.getState().dismissedAlerts["s-swarm-legacy"]).toEqual({
    swarm: "swarm:interrupted:2",
  });
  // 迁移成功后清理旧 localStorage 键
  expect(localStorage.getItem(SESSION_ORDER_KEY)).toBeNull();
  expect(localStorage.getItem(SESSION_TODO_KEY)).toBeNull();
  expect(localStorage.getItem(SESSION_DISMISSED_OUTCOME_KEY)).toBeNull();
  expect(localStorage.getItem(WORKSPACE_ORDER_KEY)).toBeNull();
});

it("worktree 会话按 repo_root 归入主仓库分组并支持按工作树分支搜索", async () => {
  const { groupWorkspaces } = await import("./sessions");
  const { workspaceKey } = await import("./session-meta");
  const baseSession = {
    id: "ses_main",
    title: "Main session",
    model: "m",
    permission: "full" as const,
    engine: "standard" as const,
    autonomy: "default" as const,
    plan_active: false,
    grill: "off" as const,
    pending_plans: 0,
    fast_mode: false,
    engine_locked: false,
    delegation_depth: 0,
    cwd: "/repos/moc",
    created_at_ms: 10,
    updated_at_ms: 100,
  };
  const wtSession = {
    ...baseSession,
    id: "ses_wt",
    title: "Feature in worktree",
    cwd: "/home/u/.moc/worktrees/moc-abc/wt_1",
    updated_at_ms: 200,
    worktree: {
      id: "wt_1",
      repo_root: "/repos/moc",
      path: "/home/u/.moc/worktrees/moc-abc/wt_1",
      base_branch: "main",
      branch: "feat/cool-wt",
      managed: true,
      status: "active" as const,
    },
  };
  expect(workspaceKey(wtSession)).toBe("/repos/moc");
  const groups = groupWorkspaces([baseSession, wtSession], []);
  expect(groups).toHaveLength(1);
  expect(groups[0].cwd).toBe("/repos/moc");
  expect(groups[0].sessions.map((s) => s.id)).toEqual(["ses_wt", "ses_main"]);

  const filtered = groupWorkspaces([baseSession, wtSession], [], "cool-wt");
  expect(filtered).toHaveLength(1);
  expect(filtered[0].sessions.map((s) => s.id)).toEqual(["ses_wt"]);
});
