import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AppRail } from "@/components/layout/app-rail";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { useSessionAlertSync } from "@/lib/session-alerts";
import {
  notifyStatusTransition,
  resetAlertDedupeForTest,
  setAlertOpenSessionHandler,
} from "@/lib/session-notify";
import type { SessionInfo, SessionStatusSummary } from "@/protocol/types";
import { usePrefs } from "@/store/prefs";
import { SESSION_DISMISSED_OUTCOME_KEY, useSessionMeta } from "@/store/session-meta";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";

vi.mock("@/lib/use-narrow", () => ({ useNarrow: () => false }));

const alertSession: SessionInfo = {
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

function SyncHarness() {
  useSessionAlertSync();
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
  vi.restoreAllMocks();
  localStorage.removeItem(SESSION_DISMISSED_OUTCOME_KEY);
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
    todoOrderByCwd: {},
    unread: {},
    todos: {},
    dismissedAlerts: {},
    workspaceOrder: [],
    recentWorkspaces: [],
  });
});

it("根据全局会话状态同步浏览器标题前缀与动态 Favicon 角标", () => {
  const link = document.createElement("link");
  link.setAttribute("rel", "icon");
  link.setAttribute("href", "/favicon.svg");
  document.head.appendChild(link);

  useSessions.setState({ list: [alertSession] });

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
  act(() => useTabs.setState({ open: [alertSession.id], active: alertSession.id }));
  expect(document.title).toBe("[Action · 1] 部署任务 — moc");

  // 恢复空闲后还原标题和原始图标
  act(() => {
    useSessions.getState().applyStatus({
      session_id: "s-alert",
      version: 2,
      state: "idle",
    });
  });
  expect(document.title).toBe("部署任务 — moc");
  expect(link.getAttribute("href")).toBe("/favicon.svg");
});

it("失败提醒在前台查看后消失，同一终态不重现，新失败仍提示", () => {
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  const link = document.createElement("link");
  link.rel = "icon";
  link.href = "/favicon.svg";
  document.head.appendChild(link);
  useSessions.setState({ list: [alertSession] });
  useTabs.setState({ open: [alertSession.id, "other"], active: "other" });
  const { container } = render(
    <TooltipProvider>
      <SyncHarness />
      <AppRail hasSidebar />
    </TooltipProvider>,
  );
  const errorBadge = () => container.querySelector('[data-rail-badge="error"]');
  const failure = {
    session_id: alertSession.id,
    version: 1,
    state: "idle",
    last_outcome: { operation_id: "op-1", phase: "failed", error: "rate limited" },
  } satisfies SessionStatusSummary;
  const applyStatus = useSessions.getState().applyStatus;

  act(() => applyStatus(failure));
  expect(document.title).toBe("[Failed · 1] moc");
  expect(link.getAttribute("href")).toContain("%23dc2626");
  expect(errorBadge()).toBeTruthy();

  // 后台标签页即使已选中目标会话，也要等浏览器将其切到前台才算已读。
  act(() => useTabs.setState({ active: alertSession.id }));
  expect(document.title).toBe("[Failed · 1] 部署任务 — moc");
  hidden.mockReturnValue(false);
  act(() => document.dispatchEvent(new Event("visibilitychange")));
  expect(document.title).toBe("部署任务 — moc");
  expect(link.getAttribute("href")).toBe("/favicon.svg");
  expect(useSessionMeta.getState().dismissedAlerts[alertSession.id]?.outcome).toContain("op-1");
  expect(useSessions.getState().statuses[alertSession.id]?.last_outcome).toEqual(
    failure.last_outcome,
  );

  act(() => useTabs.setState({ active: "other" }));
  // 旁路任务运行时不会清除主操作的终态；结束后仍是同一次失败。
  act(() => applyStatus({ ...failure, version: 2, state: "running" }));
  act(() => applyStatus({ ...failure, version: 3 }));
  expect(document.title).toBe("moc");
  expect(errorBadge()).toBeNull();

  act(() =>
    applyStatus({
      ...failure,
      version: 4,
      last_outcome: { ...failure.last_outcome, operation_id: "op-2" },
    }),
  );
  expect(document.title).toBe("[Failed · 1] moc");
  expect(errorBadge()).toBeTruthy();
  act(() => useTabs.setState({ active: alertSession.id }));
  expect(document.title).toBe("部署任务 — moc");
});

it("仅手动 Todo 与实时阻塞等待（权限/浏览器/Ask）保留持久提醒，蜂群暂停/中断/计划/取消已读即消", () => {
  const link = document.createElement("link");
  link.rel = "icon";
  link.href = "/favicon.svg";
  document.head.appendChild(link);
  useSessions.setState({ list: [alertSession] });
  useTabs.setState({ open: [alertSession.id, "other"], active: "other" });
  const { container } = render(
    <TooltipProvider>
      <SyncHarness />
      <AppRail hasSidebar />
    </TooltipProvider>,
  );
  const applyStatus = useSessions.getState().applyStatus;

  // 1. 蜂群暂停与中断 + 待审计划 + 已取消叠加：后台时亮提醒，切到前台查看后一次性全部消隐
  act(() =>
    applyStatus({
      session_id: alertSession.id,
      version: 1,
      state: "idle",
      pending_plans: 1,
      waiting_kind: "plan",
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 4, working: 0, queued: 0, interrupted: 1 },
      },
      last_outcome: { operation_id: "op-c", phase: "cancelled", finish_reason: "Cancelled" },
    }),
  );
  expect(document.title).toBe("[Action · 1] moc");
  expect(container.querySelector('[data-rail-badge="waiting"]')).toBeTruthy();

  act(() => useTabs.setState({ active: alertSession.id }));
  expect(document.title).toBe("部署任务 — moc");
  expect(link.getAttribute("href")).toBe("/favicon.svg");
  expect(container.querySelector("[data-rail-badge]")).toBeNull();

  // 切走后保持普通会话，不重现已读过的暂停/计划/取消提醒
  act(() => useTabs.setState({ active: "other" }));
  expect(document.title).toBe("moc");
  expect(container.querySelector("[data-rail-badge]")).toBeNull();

  // 蜂群恢复运行后再重新暂停：因为已清理旧蜂群消隐记录，会再次提醒
  act(() =>
    applyStatus({
      session_id: alertSession.id,
      version: 2,
      state: "idle",
      pending_plans: 1,
      swarm: {
        phase: "running",
        paused: false,
        pulse: { members: 4, working: 2, queued: 0, interrupted: 0 },
      },
    }),
  );
  act(() =>
    applyStatus({
      session_id: alertSession.id,
      version: 3,
      state: "idle",
      pending_plans: 1,
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 4, working: 0, queued: 0, interrupted: 0 },
      },
    }),
  );
  expect(container.querySelector('[data-rail-badge="warning"]')).toBeTruthy();
  act(() => useTabs.setState({ active: alertSession.id }));
  expect(container.querySelector("[data-rail-badge]")).toBeNull();

  // 2. 实时阻塞等待（Ask / 浏览器 / 权限）访问后依然持久保留提醒
  for (const [idx, kind] of (["ask", "browser", "permission"] as const).entries()) {
    act(() => useTabs.setState({ active: "other" }));
    act(() =>
      applyStatus({
        session_id: alertSession.id,
        version: 10 + idx,
        state: "waiting_interaction",
        waiting_kind: kind,
        pending_interactions: kind === "browser" ? 0 : 1,
        browser_waiting: kind === "browser",
      }),
    );
    act(() => useTabs.setState({ active: alertSession.id }));
    expect(document.title).toBe("[Action · 1] 部署任务 — moc");
    expect(link.getAttribute("href")).toContain("%23d97706");
  }

  // 3. 手动标记 Todo 在前台查看后依然持久保留
  act(() =>
    applyStatus({
      session_id: alertSession.id,
      version: 20,
      state: "idle",
    }),
  );
  act(() => useSessionMeta.getState().markTodo(alertSession.id));
  expect(link.getAttribute("href")).toContain("%233b6ff5");
  act(() => useTabs.setState({ active: "other" }));
  act(() => useTabs.setState({ active: alertSession.id }));
  expect(useSessionMeta.getState().todos[alertSession.id]).toBe(true);
  expect(link.getAttribute("href")).toContain("%233b6ff5");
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
  expect(created[0]?.options?.icon).toBe("/icon-192.png");

  created[0]?.onclick?.();
  expect(opened).toEqual(["s-bg"]);
});
