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
    dismissedOutcomes: {},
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

it("已读仅消隐当次异常，手动标记 Todo 与 Done 各自持久化", () => {
  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markTodo("s-1", "outcome:failed:error:op-1");

  expect(useSessionMeta.getState().todos["s-1"]).toBe(true);
  expect(useSessionMeta.getState().dismissedOutcomes["s-1"]).toBe("outcome:failed:error:op-1");
  expect(JSON.parse(localStorage.getItem(SESSION_TODO_KEY) ?? "[]")).toEqual(["s-1"]);

  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markRead("s-1", "outcome:failed:error:op-2");
  expect(useSessionMeta.getState().todos["s-1"]).toBe(true);
  expect(useSessionMeta.getState().unread["s-1"]).toBeUndefined();
  expect(JSON.parse(localStorage.getItem(SESSION_DISMISSED_OUTCOME_KEY) ?? "{}")).toEqual({
    "s-1": "outcome:failed:error:op-2",
  });

  // 手动标记为 Done 同时清除 Todo 与未读，并记住已确认的异常结束键
  useSessionMeta.getState().markUnread("s-1");
  useSessionMeta.getState().markDone("s-1", "outcome:failed:error:op-3");
  expect(useSessionMeta.getState().todos["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().unread["s-1"]).toBeUndefined();
  expect(useSessionMeta.getState().dismissedOutcomes["s-1"]).toBe("outcome:failed:error:op-3");
  expect(localStorage.getItem(SESSION_TODO_KEY)).toBeNull();

  // 会话开启新一轮运行时清除 dismissedOutcome，允许下次异常正常显现
  useSessionMeta.getState().clearDismissedOutcome("s-1");
  expect(useSessionMeta.getState().dismissedOutcomes["s-1"]).toBeUndefined();
  expect(localStorage.getItem(SESSION_DISMISSED_OUTCOME_KEY)).toBeNull();
});
