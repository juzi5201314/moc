import { afterEach, expect, it } from "vitest";
import { RECENT_WORKSPACES_KEY, SESSION_ORDER_KEY, useSessionMeta } from "./session-meta";

afterEach(() => {
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  useSessionMeta.setState({ orderByCwd: {}, unread: {}, workspaceOrder: [], recentWorkspaces: [] });
});

it("活动上提会话和自动工作区顺序，保持其余位置并持久化", () => {
  useSessionMeta.setState({
    orderByCwd: { "/repo/a": ["s-1", "s-2", "s-3"], "/repo/b": ["s-4", "s-5"] },
    recentWorkspaces: ["/repo/b", "/repo/a"],
  });

  useSessionMeta.getState().bumpSession("/repo/a", "s-3");
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });
  expect(JSON.parse(localStorage.getItem(SESSION_ORDER_KEY) ?? "{}")).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });

  expect(JSON.parse(localStorage.getItem(RECENT_WORKSPACES_KEY) ?? "[]")).toEqual([
    "/repo/a",
    "/repo/b",
  ]);
  const before = useSessionMeta.getState();
  before.bumpSession("/repo/a", "s-3");
  expect(useSessionMeta.getState()).toBe(before);
});
