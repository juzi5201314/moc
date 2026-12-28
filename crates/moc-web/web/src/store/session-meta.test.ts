import { afterEach, expect, it } from "vitest";
import {
  RECENT_WORKSPACES_KEY,
  SESSION_DISMISSED_OUTCOME_KEY,
  SESSION_ORDER_KEY,
  SESSION_TODO_KEY,
  SESSION_UNREAD_KEY,
  useSessionMeta,
} from "./session-meta";

afterEach(() => {
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  localStorage.removeItem(SESSION_UNREAD_KEY);
  localStorage.removeItem(SESSION_TODO_KEY);
  localStorage.removeItem(SESSION_DISMISSED_OUTCOME_KEY);
  useSessionMeta.setState({
    orderByCwd: {},
    unread: {},
    todos: {},
    dismissedAlerts: {},
    workspaceOrder: [],
    recentWorkspaces: [],
  });
});

it("活动仅上提工作区内会话，保持工作区位置并持久化会话顺序", () => {
  useSessionMeta.setState({
    orderByCwd: { "/repo/a": ["s-1", "s-2", "s-3"], "/repo/b": ["s-4", "s-5"] },
  });
  useSessionMeta.getState().trackEmptyWorkspaces(["/repo/b", "/repo/a"]);
  const workspaces = useSessionMeta.getState().recentWorkspaces;

  useSessionMeta.getState().bumpSession("/repo/a", "s-3");
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });
  expect(JSON.parse(localStorage.getItem(SESSION_ORDER_KEY) ?? "{}")).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });

  expect(useSessionMeta.getState().recentWorkspaces).toBe(workspaces);
  expect(JSON.parse(localStorage.getItem(RECENT_WORKSPACES_KEY) ?? "[]")).toEqual([
    "/repo/b",
    "/repo/a",
  ]);
  const before = useSessionMeta.getState();
  before.bumpSession("/repo/a", "s-3");
  expect(useSessionMeta.getState()).toBe(before);
});

it("已读按维度独立消隐当次一次性提醒，手动标记 Todo 与 Done 各自持久化", () => {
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
  expect(JSON.parse(localStorage.getItem(SESSION_TODO_KEY) ?? "[]")).toEqual(["s-1"]);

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

  // 手动标记为 Done 同时清除 Todo 与未读，并记住已确认的提醒指纹
  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markDone("s-1", "outcome:failed:error:op-3");
  expect(useSessionMeta.getState().todos["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().unread["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toEqual({
    outcome: "outcome:failed:error:op-3",
    plan: "plan:1",
  });
  expect(localStorage.getItem(SESSION_TODO_KEY)).toBeNull();

  // 清空剩余维度后移除整条记录与 localStorage 键
  useSessionMeta.getState().clearDismissedAlerts("s-1");
  expect(useSessionMeta.getState().dismissedAlerts["s-1"]).toBeUndefined();
  expect(localStorage.getItem(SESSION_DISMISSED_OUTCOME_KEY)).toBeNull();

  // 兼容旧版 localStorage 字符串值迁移
  localStorage.setItem(
    SESSION_DISMISSED_OUTCOME_KEY,
    JSON.stringify({ "s-legacy": "outcome:failed:error:op-old" }),
  );
  window.dispatchEvent(new StorageEvent("storage", { key: SESSION_DISMISSED_OUTCOME_KEY }));
  expect(useSessionMeta.getState().dismissedAlerts["s-legacy"]).toEqual({
    outcome: "outcome:failed:error:op-old",
  });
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
  expect(groups[0].sessions.map((s) => s.id)).toEqual(["ses_main", "ses_wt"]);

  const filtered = groupWorkspaces([baseSession, wtSession], [], "cool-wt");
  expect(filtered).toHaveLength(1);
  expect(filtered[0].sessions.map((s) => s.id)).toEqual(["ses_wt"]);
});
