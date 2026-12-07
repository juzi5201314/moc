import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { useDocumentStatusSync } from "@/lib/session-alerts";
import {
  notifyStatusTransition,
  resetAlertDedupeForTest,
  setAlertOpenSessionHandler,
} from "@/lib/session-notify";
import type { SessionInfo } from "@/protocol/types";
import { usePrefs } from "@/store/prefs";
import { useSessionMeta } from "@/store/session-meta";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";

function SyncHarness() {
  useDocumentStatusSync();
  return null;
}

const initialSessions = useSessions.getState();
const initialTabs = useTabs.getState();
const initialPrefs = usePrefs.getState();
const originalNotification = window.Notification;
const originalTitle = document.title;

beforeEach(() => {
  useI18n.setState({ locale: "en" });
  resetAlertDedupeForTest();
});

afterEach(() => {
  cleanup();
  document.title = originalTitle;
  for (const el of document.querySelectorAll('link[rel="icon"]')) {
    el.remove();
  }
  Object.defineProperty(window, "Notification", {
    configurable: true,
    value: originalNotification,
  });
  setAlertOpenSessionHandler(() => {});
  useSessions.setState(initialSessions, true);
  useTabs.setState(initialTabs, true);
  usePrefs.setState(initialPrefs, true);
  useSessionMeta.setState({
    orderByCwd: {},
    unread: {},
    todos: {},
    dismissedOutcomes: {},
    workspaceOrder: [],
    recentWorkspaces: [],
  });
});

it("根据全局会话状态同步浏览器标题前缀与动态 Favicon 角标", () => {
  const link = document.createElement("link");
  link.setAttribute("rel", "icon");
  link.setAttribute("href", "/favicon.svg");
  document.head.appendChild(link);

  const session: SessionInfo = {
    id: "s-alert",
    title: "部署任务",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 1,
    updated_at_ms: 1,
  };
  useSessions.setState({ list: [session] });

  render(<SyncHarness />);
  expect(document.title).toBe("moc");
  expect(link.getAttribute("href")).toBe("/favicon.svg");

  // 切入等待审批态后：标题显示 [Action · 1]，Favicon 切换为含警告圆点的 SVG data URI
  act(() => {
    useSessions.getState().applyStatus({
      session_id: "s-alert",
      version: 1,
      state: "waiting_interaction",
      waiting_kind: "permission",
      pending_interactions: 1,
    });
  });
  expect(document.title).toBe("[Action · 1] moc");
  expect(link.getAttribute("href")).toContain("data:image/svg+xml");
  expect(link.getAttribute("href")).toContain("%23d97706");

  // 恢复空闲后还原标题和原始图标
  act(() => {
    useSessions.getState().applyStatus({
      session_id: "s-alert",
      version: 2,
      state: "idle",
    });
  });
  expect(document.title).toBe("moc");
  expect(link.getAttribute("href")).toBe("/favicon.svg");
});

it("后台会话进入等待或失败状态时发送去重桌面通知，点击可打开目标会话", () => {
  const created: MockNotification[] = [];
  class MockNotification {
    static permission: NotificationPermission = "granted";
    readonly title: string;
    readonly options?: NotificationOptions;
    onclick: (() => void) | null = null;
    close = vi.fn();
    constructor(title: string, options?: NotificationOptions) {
      this.title = title;
      this.options = options;
      created.push(this);
    }
  }
  Object.defineProperty(window, "Notification", {
    configurable: true,
    value: MockNotification,
  });

  usePrefs.setState({ notify: true });
  useTabs.setState({ open: ["other"], active: "other" });
  const opened: string[] = [];
  setAlertOpenSessionHandler((id) => opened.push(id));

  const session: SessionInfo = {
    id: "s-bg",
    title: "登录站点",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 1,
    updated_at_ms: 1,
  };
  const nextSummary = {
    session_id: "s-bg",
    version: 2,
    state: "waiting_interaction" as const,
    waiting_kind: "browser" as const,
    browser_waiting: true,
  };
  notifyStatusTransition(
    session,
    { session_id: "s-bg", version: 1, state: "running" },
    nextSummary,
  );
  // 同一状态下重复推送不应重复触发通知
  notifyStatusTransition(session, nextSummary, { ...nextSummary, version: 3 });

  expect(created).toHaveLength(1);
  expect(created[0]?.title).toBe("Browser needs your action");
  expect(created[0]?.options?.body).toBe("登录站点");

  created[0]?.onclick?.();
  expect(opened).toEqual(["s-bg"]);
});
