import { afterEach, expect, it } from "vitest";
import { SESSION_ORDER_KEY, useSessionMeta } from "./session-meta";

afterEach(() => {
  localStorage.removeItem(SESSION_ORDER_KEY);
  useSessionMeta.setState({ orderByCwd: {}, unread: {}, workspaceOrder: [] });
});

it("发消息上提：已排序会话移到所在工作区最前并持久化，未排序或已在最前时不变", () => {
  useSessionMeta.setState({
    orderByCwd: { "/repo/a": ["s-1", "s-2", "s-3"], "/repo/b": ["s-4", "s-5"] },
  });

  useSessionMeta.getState().bumpSession("s-3");
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });
  expect(JSON.parse(localStorage.getItem(SESSION_ORDER_KEY) ?? "{}")).toEqual({
    "/repo/a": ["s-3", "s-1", "s-2"],
    "/repo/b": ["s-4", "s-5"],
  });

  const before = useSessionMeta.getState().orderByCwd;
  useSessionMeta.getState().bumpSession("s-3");
  useSessionMeta.getState().bumpSession("s-unknown");
  expect(useSessionMeta.getState().orderByCwd).toBe(before);
});
