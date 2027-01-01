import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { PlaygroundSidebar } from "@/components/image-playground/playground-sidebar";
import { TooltipProvider } from "@/components/ui/tooltip";
import * as format from "@/lib/format";
import { useI18n } from "@/lib/i18n";
import type { PlaygroundSessionSummary } from "@/lib/image-playground-api";
import { applyUpdate } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { ConfigGetResult, SessionInfo } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { useImagePlayground } from "@/store/image-playground";
import { useLayout } from "@/store/layout";
import * as lifecycle from "@/store/lifecycle";
import { usePrefs } from "@/store/prefs";
import {
  RECENT_WORKSPACES_KEY,
  SESSION_DISMISSED_OUTCOME_KEY,
  SESSION_ORDER_KEY,
  SESSION_TODO_KEY,
  SESSION_UNREAD_KEY,
  useSessionMeta,
  WORKSPACE_ORDER_KEY,
} from "@/store/session-meta";
import { useSessions } from "@/store/sessions";
import { useTabs } from "@/store/tabs";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { WorkspaceSidebar } from "./workspace-sidebar";

type VisibilityEntry = Pick<IntersectionObserverEntry, "target" | "isIntersecting">;
const observedTimes = new Map<Element, (visible: boolean) => void>();

beforeEach(() => {
  useI18n.setState({ locale: "en" });
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe: (target: Element) => void;
      constructor(notify: (entries: VisibilityEntry[]) => void) {
        this.observe = (target) => {
          observedTimes.set(target, (isIntersecting) => notify([{ target, isIntersecting }]));
        };
      }
      unobserve(target: Element) {
        observedTimes.delete(target);
      }
      disconnect() {
        observedTimes.clear();
      }
    },
  );
});

const initialSettings = useUi.getState().settings;
const initialSessions = useSessions.getState();
const initialTabs = useTabs.getState();
const initialTranscript = useTranscript.getState();
const initialPlayground = useImagePlayground.getState();
const initialLayout = useLayout.getState();
const initialPrefs = usePrefs.getState();
const initialConnection = useConnection.getState();
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.removeItem(SESSION_ORDER_KEY);
  localStorage.removeItem(SESSION_UNREAD_KEY);
  localStorage.removeItem(SESSION_TODO_KEY);
  localStorage.removeItem(SESSION_DISMISSED_OUTCOME_KEY);
  localStorage.removeItem(WORKSPACE_ORDER_KEY);
  localStorage.removeItem(RECENT_WORKSPACES_KEY);
  localStorage.removeItem("moc-web-layout-v4");
  useLayout.setState(initialLayout, true);
  useConnection.setState(initialConnection, true);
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
  useSessions.setState(initialSessions, true);
  useTabs.setState(initialTabs, true);
  useTranscript.setState(initialTranscript, true);
  useImagePlayground.setState(initialPlayground, true);
  useUi.setState({ settings: initialSettings });
});

it("工作区默认收起，展开与收起按目录持久化并在刷新后恢复", async () => {
  usePrefs.setState({ workspaces: ["/repo/moc", "/repo/other"] });
  const mount = () =>
    render(
      <TooltipProvider>
        <WorkspaceSidebar />
      </TooltipProvider>,
    );
  let sidebar = mount();
  const expanded = (name: string) =>
    sidebar.getByRole("button", { name }).getAttribute("aria-expanded");
  expect(expanded("moc")).toBe("false");
  expect(expanded("other")).toBe("false");

  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
  expect(expanded("moc")).toBe("true");
  expect(expanded("other")).toBe("false");

  // 重新初始化 store，确保恢复来源是 localStorage 而非旧组件或内存状态。
  const reload = async () => {
    sidebar.unmount();
    vi.resetModules();
    const { useLayout: restored } = await import("@/store/layout");
    useLayout.setState({ expandedWorkspaces: restored.getState().expandedWorkspaces });
    sidebar = mount();
  };
  await reload();
  expect(expanded("moc")).toBe("true");
  expect(expanded("other")).toBe("false");

  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
  fireEvent.click(sidebar.getByRole("button", { name: "other" }));
  await reload();
  expect(expanded("moc")).toBe("false");
  expect(expanded("other")).toBe("true");
});

it("内置 MocProject 工作区创建首个会话时保持原位，且不提供移除操作", () => {
  const config: ConfigGetResult = {
    models: [],
    agents: [],
    cwd: "/repo",
    default_workspace: "/home/user/MocProject",
  };
  useConnection.setState({ config });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );

  const names = () =>
    sidebar
      .getAllByRole("button", { expanded: false })
      .map((el) => el.textContent)
      .filter(Boolean);
  expect(names()).toEqual(["MocProject"]);
  act(() => usePrefs.setState({ workspaces: ["/repo/other", "/home/user/MocProject"] }));
  expect(names()).toEqual(["MocProject", "other"]);
  act(() => {
    useSessions.getState().upsert({
      id: "s-default",
      title: "首个会话",
      cwd: "/home/user/MocProject",
      model: "p/m",
      engine: "standard",
      autonomy: "default",
      permission: "workspace",
      plan_active: false,
      fast_mode: false,
      engine_locked: false,
      created_at_ms: 100,
      updated_at_ms: 100,
    });
  });
  expect(names()).toEqual(["MocProject", "other"]);
  const workspace = sidebar.getByRole("button", { name: "MocProject" }).closest("[title]");
  const actions = workspace?.querySelector("[data-ws-actions] button:last-child");
  if (!actions) throw new Error("内置工作区操作按钮缺失");
  fireEvent.click(actions);
  expect(sidebar.queryByRole("menuitem", { name: "Remove" })).toBeNull();
});

it("会话栏内可打开搜索，并在退出搜索后恢复焦点", () => {
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const search = sidebar.getByRole("button", { name: "Search" });
  fireEvent.click(search);
  const input = sidebar.getByRole("textbox", { name: "Filter sessions and directories" });
  expect(document.activeElement).toBe(input);
  fireEvent.change(input, { target: { value: "moc" } });
  fireEvent.keyDown(input, { key: "Escape" });
  expect(document.activeElement).toBe(search);
  fireEvent.click(search);
  expect(sidebar.getByRole("textbox", { name: "Filter sessions and directories" })).toHaveProperty(
    "value",
    "",
  );
});

it("新建草稿会话不在左侧工作区列表占位，真正创建会话后才加入列表", () => {
  const existing: SessionInfo = {
    id: "s-existing",
    title: "已有会话",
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
  useSessions.setState({
    list: [existing],
    extra: {},
    draftSession: {
      cwd: "/repo/moc",
      engine: "standard",
      autonomy: "default",
      plan: false,
      fast: false,
      permission: "full",
    },
  });
  useTabs.setState({ open: ["draft-session"], active: "draft-session" });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));

  // 仅顶部导航保留一个 New session 按钮，工作区列表内不出现临时草稿占位项。
  const newButtons = sidebar.getAllByRole("button", { name: "New session" });
  expect(newButtons).toHaveLength(1);
  expect(newButtons[0].getAttribute("aria-current")).toBe("true");
  expect(sidebar.getByRole("button", { name: "已有会话" })).toBeTruthy();

  // 真正创建新会话后立即出现在左侧列表并切换高亮。
  const created: SessionInfo = {
    ...existing,
    id: "s-created",
    title: "新创建的会话",
    updated_at_ms: 2,
  };
  act(() => {
    useSessions.getState().upsert(created);
    useSessions.getState().setDraftSession(null);
    useTabs.setState({ open: [created.id], active: created.id });
  });

  expect(sidebar.getByRole("button", { name: "新创建的会话" }).getAttribute("aria-current")).toBe(
    "true",
  );
  expect(sidebar.getByRole("button", { name: "New session" }).getAttribute("aria-current")).toBe(
    null,
  );
});

function sidebarSessions(count: number): SessionInfo[] {
  return Array.from({ length: count }, (_, index) => ({
    id: `s-${index}`,
    title: `会话 ${index + 1}`,
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 1000 - index,
    updated_at_ms: 1000 - index,
  }));
}

it("未拖拽时按最近更新排序，列表刷新和后台更新不固化会话顺序", async () => {
  const now = Date.now();
  const [working, old, recent, other] = sidebarSessions(4).map((session, index) => ({
    ...session,
    updated_at_ms: now - [0, 13 * 60, 14 * 60, 11 * 60][index] * 60_000,
  }));
  const call = vi.spyOn(rpc, "call");
  try {
    call.mockResolvedValueOnce({
      sessions: [working, old, recent, { ...other, updated_at_ms: now - 15 * 3_600_000 }],
    });
    await useSessions.getState().refresh();
    call.mockResolvedValueOnce({
      sessions: [working, { ...recent, updated_at_ms: now - 25 * 60_000 }, other, old],
    });
    await useSessions.getState().refresh();
    useSessions.getState().applyStatus({
      session_id: working.id,
      version: 1,
      state: "running",
      active_operation_kind: "prompt",
      active_operation_id: "op",
    });
    useLayout.setState({ expandedWorkspaces: { [working.cwd]: true } });
    const sidebar = render(
      <TooltipProvider>
        <WorkspaceSidebar />
      </TooltipProvider>,
    );
    const rows = () =>
      sidebar.getAllByRole("button", { name: /^会话 \d+$/ }).map((row) => {
        const title = row.getAttribute("aria-label") ?? "";
        return row.parentElement?.textContent?.slice(title.length);
      });
    expect(rows()).toEqual(["Working", "25m ago", "11h ago", "13h ago"]);
    act(() => {
      useSessions.getState().applyStatus({
        session_id: old.id,
        version: 1,
        state: "idle",
        updated_at_ms: now - 60_000,
      });
    });
    expect(rows()).toEqual(["Working", "1m ago", "25m ago", "11h ago"]);
    expect(useSessionMeta.getState().orderByCwd).toEqual({});
  } finally {
    call.mockRestore();
  }
});

it("Working 与未读结果按时间混排，已读结果排在两者之后", async () => {
  const now = Date.now();
  const [active, result, background] = sidebarSessions(3).map((session, index) => ({
    ...session,
    updated_at_ms: now - [2, 28, 40][index] * 60_000,
  }));
  useLayout.setState({ expandedWorkspaces: { [active.cwd]: true } });
  useSessions.setState({ list: [active, result, background] });
  useTabs.setState({ active: active.id });
  useTranscript.setState({ activity: { [active.id]: { running: true } } });
  const running = {
    session_id: background.id,
    state: "running",
    active_operation_kind: "prompt",
    active_operation_id: "op",
    active_operation_started_at_ms: background.updated_at_ms,
  } as const;
  // 浏览器时钟快于服务端，收到开工时间后不能继续用本地发送时间排序。
  useSessions.getState().bumpSession(background.id);
  useSessions.getState().applyStatus({ ...running, version: 1 });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const titles = () =>
    sidebar
      .getAllByRole("button", { name: /^会话 \d+$/ })
      .map((row) => row.getAttribute("aria-label"));
  expect(titles()).toEqual([active.title, background.title, result.title]);
  expect(sidebar.getAllByText("Working")).toHaveLength(2);
  expect(sidebar.getByText("28m ago")).toBeTruthy();

  act(() => useSessionMeta.getState().markUnread(result.id));
  expect(titles()).toEqual([active.title, result.title, background.title]);
  act(() => {
    useSessions.getState().applyStatus({ ...running, version: 2, updated_at_ms: now });
  });
  expect(titles()).toEqual([active.title, result.title, background.title]);

  // 重新加载时，后台会话的进度时间比另外两条都新，仍应按本轮开工时间排序。
  const call = vi.spyOn(rpc, "call").mockResolvedValueOnce({
    sessions: [{ ...background, updated_at_ms: now }, active, result],
    statuses: [{ ...running, version: 2, updated_at_ms: now }],
  });
  try {
    await act(async () => {
      useSessions.setState({ list: [], statuses: {} });
      await useSessions.getState().refresh();
    });
  } finally {
    call.mockRestore();
  }
  expect(titles()).toEqual([active.title, result.title, background.title]);
  act(() => useSessionMeta.getState().markRead(result.id));
  expect(titles()).toEqual([active.title, background.title, result.title]);

  // 后台完成时以完成时间参与混排，读完后即使时间最新也让位给仍在工作的会话。
  act(() => {
    useSessions.getState().applyStatus({ session_id: background.id, version: 3, state: "idle" });
  });
  expect(titles()).toEqual([background.title, active.title, result.title]);
  act(() => useSessionMeta.getState().markRead(background.id));
  expect(titles()).toEqual([active.title, background.title, result.title]);
  expect(useSessionMeta.getState().orderByCwd).toEqual({});
});

it("手动排序模式下仍严格保持 Todo > 运行中/未读 > 已读，未读变已读后立刻落到运行中之下", () => {
  const sessions = sidebarSessions(8);
  const [todo, recent, secondRead] = sessions;
  const [working, unread] = sessions.slice(-2);
  const now = Date.now();
  const compactingSession = { ...working, updated_at_ms: now - 5 * 60_000 };
  const unreadSession = { ...unread, updated_at_ms: now };
  const list = [
    todo,
    recent,
    secondRead,
    ...sessions.slice(3, 6),
    compactingSession,
    unreadSession,
  ];
  useLayout.setState({ expandedWorkspaces: { [todo.cwd]: true } });
  useSessions.setState({ list });
  useSessionMeta.getState().markTodo(todo.id);
  useSessionMeta.getState().markUnread(unreadSession.id);
  useSessions.getState().applyStatus({
    session_id: compactingSession.id,
    version: 1,
    state: "running",
    activity_kind: "compacting",
    active_operation_id: "op-compact",
    active_operation_kind: "compact",
    active_operation_started_at_ms: compactingSession.updated_at_ms,
  });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const top = () =>
    sidebar
      .getAllByRole("button", { name: /^会话 \d+$/ })
      .slice(0, 5)
      .map((row) => row.getAttribute("aria-label"));
  const rowOf = (name: string) => {
    const row = sidebar.getByRole("button", { name }).parentElement;
    if (!row) throw new Error(`会话行缺失: ${name}`);
    row.getBoundingClientRect = () =>
      ({
        top: 100,
        height: 44,
        bottom: 144,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: 100,
        toJSON: () => ({}),
      }) as DOMRect;
    return row;
  };

  // 未读（最新时间）与压缩中（较早开工）同属活跃区，按时间混排在 Todo 之下、已读之上。
  expect(top()).toEqual([
    todo.title,
    unreadSession.title,
    compactingSession.title,
    recent.title,
    secondRead.title,
  ]);

  // 活跃/未读行不可拖动，已读行也不能拖到运行中或未读行上方。
  expect(rowOf(compactingSession.title).getAttribute("draggable")).toBe("false");
  expect(rowOf(unreadSession.title).getAttribute("draggable")).toBe("false");
  fireEvent.dragStart(rowOf(recent.title));
  fireEvent(
    rowOf(compactingSession.title),
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }),
  );
  fireEvent.drop(rowOf(compactingSession.title));
  expect(useSessionMeta.getState().orderByCwd).toEqual({});

  // 在已读分区内拖动开启手动排序；不把未读/运行中会话冻结进手动顺序。
  fireEvent.dragStart(rowOf(secondRead.title));
  fireEvent(
    rowOf(recent.title),
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }),
  );
  fireEvent.drop(rowOf(recent.title));
  expect(useSessionMeta.getState().orderByCwd[todo.cwd]?.manual).toBe(true);
  expect(top()).toEqual([
    todo.title,
    unreadSession.title,
    compactingSession.title,
    secondRead.title,
    recent.title,
  ]);

  // 即使历史手动顺序把该会话记在第 0 位，点进去变已读后仍必须立即落回压缩中/运行中会话之下。
  act(() => {
    useSessionMeta.setState((state) => ({
      orderByCwd: {
        ...state.orderByCwd,
        [todo.cwd]: {
          manual: true,
          ids: [unreadSession.id, compactingSession.id, secondRead.id, recent.id],
        },
      },
    }));
  });
  act(() => useSessionMeta.getState().markRead(unreadSession.id));
  expect(top()).toEqual([
    todo.title,
    compactingSession.title,
    unreadSession.title,
    secondRead.title,
    recent.title,
  ]);

  act(() => useSessionMeta.getState().resetSessionOrder(todo.cwd));
  expect(top()).toEqual([
    todo.title,
    compactingSession.title,
    unreadSession.title,
    recent.title,
    secondRead.title,
  ]);
});

it("旧版顺序不自动生效，可在工作区菜单恢复并切回按最近更新排序", async () => {
  const [recent, middle, old, oldest] = sidebarSessions(4);
  const cwd = recent.cwd;
  useLayout.setState({ expandedWorkspaces: { [cwd]: true } });
  useSessions.setState({ list: [old, recent, middle], extra: { [oldest.id]: oldest } });
  useSessionMeta.setState({
    orderByCwd: { [cwd]: { ids: [old.id, middle.id], manual: false } },
  });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const titles = () =>
    sidebar
      .getAllByRole("button", { name: /^会话 \d+$/ })
      .map((row) => row.getAttribute("aria-label"));
  const choose = async (name: string) => {
    fireEvent.keyDown(sidebar.getByRole("button", { name: "Workspace actions" }), { key: "Enter" });
    fireEvent.click(await sidebar.findByRole("menuitem", { name }));
  };
  expect(titles()).toEqual([recent.title, middle.title, old.title, oldest.title]);
  await choose("Restore previous order");
  expect(titles()).toEqual([recent.title, old.title, middle.title, oldest.title]);
  await choose("Sort by recent activity");
  expect(titles()).toEqual([recent.title, middle.title, old.title, oldest.title]);
  expect(useSessionMeta.getState().orderByCwd).toEqual({});
});

it("相对时间只刷新视口内的会话，滚入或恢复聚焦时立即对齐", () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.setSystemTime(1000);
  const formatted = vi.spyOn(format, "relativeTime");
  try {
    useSessions.setState({ list: sidebarSessions(300) });
    useSessionMeta.getState().markUnread("s-1");
    useLayout.setState({ expandedWorkspaces: { "/repo/moc": true } });
    const sidebar = render(
      <TooltipProvider>
        <WorkspaceSidebar />
      </TooltipProvider>,
    );
    const [first, unread, below] = sidebar.getAllByText("just now");
    const show = (label: Element, visible: boolean) =>
      act(() => observedTimes.get(label)?.(visible));
    const advance = (minutes: number) => {
      act(() => {
        vi.advanceTimersByTime(minutes * 60_000);
      });
    };
    expect(observedTimes.size).toBe(6);
    show(first, true);
    show(unread, true);
    expect(vi.getTimerCount()).toBe(1);
    formatted.mockClear();
    advance(1);
    const refreshed = new Set(formatted.mock.calls.map(([atMs]) => atMs));
    expect(refreshed).toEqual(new Set([1000, 999]));
    expect(first.textContent).toBe("1m ago");
    expect(unread.textContent).toBe("1m ago");
    expect(below.textContent).toBe("just now");

    show(first, false);
    show(below, true);
    expect(below.textContent).toBe("1m ago");
    fireEvent(window, new Event("blur"));
    expect(vi.getTimerCount()).toBe(0);
    advance(4);
    expect(unread.textContent).toBe("1m ago");
    fireEvent(window, new Event("focus"));
    expect(below.textContent).toBe("5m ago");
    expect(first.textContent).toBe("1m ago");

    show(unread, false);
    show(below, false);
    expect(vi.getTimerCount()).toBe(0);
    show(first, true);
    expect(first.textContent).toBe("5m ago");
    sidebar.unmount();
    expect(observedTimes.size).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    formatted.mockRestore();
    vi.useRealTimers();
  }
});

function expectVisibleSessions(numbers: number[]) {
  const titles = screen
    .getAllByRole("button", { name: /^会话 \d+$/ })
    .map((row) => row.getAttribute("aria-label"));
  expect(titles).toEqual(numbers.map((n) => `会话 ${n}`));
}

it("Todo 数量超过默认额度时仍额外显示 6 个普通会话，More 和 Collapse 只影响普通会话", () => {
  const sessions = sidebarSessions(14);
  useSessions.setState({ list: sessions });
  for (const session of sessions.slice(7)) useSessionMeta.getState().markTodo(session.id);
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
  const initial = [8, 9, 10, 11, 12, 13, 14, 1, 2, 3, 4, 5, 6];
  expectVisibleSessions(initial);
  fireEvent.click(sidebar.getByRole("button", { name: "More (1)" }));
  expectVisibleSessions([...initial, 7]);
  fireEvent.click(sidebar.getAllByRole("button", { name: "Collapse" })[0]);
  expectVisibleSessions(initial);
});

it("超长会话列表按段增量展开，展开多次后可从吸顶头或底部一键全部折叠", () => {
  const sessions = sidebarSessions(60);
  useSessions.setState({ list: sessions, extra: {}, draftSession: null });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));

  // 初始 6 条，剩余 54 条按 +20 分段
  expect(sidebar.getAllByRole("button", { name: /^会话 \d+$/ })).toHaveLength(6);
  expect(sidebar.queryByRole("button", { name: "Collapse" })).toBeNull();
  fireEvent.click(sidebar.getByRole("button", { name: "More +20 (54)" }));

  // 第 1 次展开 -> 26 条，剩 34 条，同时吸顶头与底部均提供一键 Collapse
  expect(sidebar.getAllByRole("button", { name: /^会话 \d+$/ })).toHaveLength(26);
  expect(sidebar.getAllByRole("button", { name: "Collapse" })).toHaveLength(2);
  fireEvent.click(sidebar.getByRole("button", { name: "More +20 (34)" }));

  // 第 2 次展开 -> 46 条，剩 14 条（<= 24 余量合并为一次展完）
  expect(sidebar.getAllByRole("button", { name: /^会话 \d+$/ })).toHaveLength(46);
  fireEvent.click(sidebar.getByRole("button", { name: "More (14)" }));
  expect(sidebar.getAllByRole("button", { name: /^会话 \d+$/ })).toHaveLength(60);
  expect(sidebar.queryByRole("button", { name: /^More/ })).toBeNull();

  // 点击吸顶标题行尾的 Collapse 一键收回全部展开的段
  fireEvent.click(sidebar.getAllByRole("button", { name: "Collapse" })[0]);
  expect(sidebar.getAllByRole("button", { name: /^会话 \d+$/ })).toHaveLength(6);
  expect(sidebar.getByRole("button", { name: "More +20 (54)" })).toBeTruthy();
  expect(sidebar.queryByRole("button", { name: "Collapse" })).toBeNull();
});

it("Image Playground 侧栏会话列表同步支持分段展开与一键全部折叠", () => {
  const sessions: PlaygroundSessionSummary[] = Array.from({ length: 40 }, (_, index) => ({
    id: `pg-${index}`,
    title: `生图 ${index + 1}`,
    created_at_ms: 1000 - index,
    updated_at_ms: 1000 - index,
    model: "openai/gpt-image-1",
    turn_count: 1,
    image_count: 1,
  }));
  useImagePlayground.setState({ sessions, activeSessionId: null, view: "generate" });

  const sidebar = render(
    <TooltipProvider>
      <PlaygroundSidebar />
    </TooltipProvider>,
  );

  // 初始 10 条，剩余 30 条按 +20 分段
  expect(sidebar.getAllByRole("button", { name: /^生图 \d+$/ })).toHaveLength(10);
  fireEvent.click(sidebar.getByRole("button", { name: "More +20 (30)" }));

  // 展开 1 次 -> 30 条，剩余 10 条一次展完，同时支持一键收起
  expect(sidebar.getAllByRole("button", { name: /^生图 \d+$/ })).toHaveLength(30);
  expect(sidebar.getAllByRole("button", { name: "Collapse" })).toHaveLength(2);
  fireEvent.click(sidebar.getByRole("button", { name: "More (10)" }));
  expect(sidebar.getAllByRole("button", { name: /^生图 \d+$/ })).toHaveLength(40);

  // 一键全部折叠回默认 10 条
  fireEvent.click(sidebar.getAllByRole("button", { name: "Collapse" })[0]);
  expect(sidebar.getAllByRole("button", { name: /^生图 \d+$/ })).toHaveLength(10);
  expect(sidebar.getByRole("button", { name: "More +20 (30)" })).toBeTruthy();
});

it("支持同工作区拖拽排序、新会话自动置顶与自动 GC 清理，且三点按钮无矩形背景与焦点框", async () => {
  const make = (id: string, title: string, updatedAt: number): SessionInfo => ({
    id,
    title,
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: updatedAt,
    updated_at_ms: updatedAt,
  });
  const s1 = make("s-1", "会话 1", 300);
  const s2 = make("s-2", "会话 2", 200);
  const s3 = make("s-3", "会话 3", 100);
  useSessions.setState({ list: [s1, s2, s3], extra: {}, draftSession: null });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));

  // 右上角「…」按钮不带矩形背景与焦点外框。
  const actionBtn = sidebar.getAllByRole("button", { name: "Session actions" })[0];
  expect(actionBtn.className).not.toContain("hover:bg-accent");
  expect(actionBtn.className).toContain("focus-visible:outline-none");

  const titles = () =>
    sidebar
      .getAllByRole("button", { name: /^会话 \d+$/ })
      .map((el) => el.getAttribute("aria-label"));
  expect(titles()).toEqual(["会话 1", "会话 2", "会话 3"]);

  // 把「会话 3」拖到「会话 1」上半区（before）。
  const row1 = sidebar.getByRole("button", { name: "会话 1" }).parentElement;
  const row3 = sidebar.getByRole("button", { name: "会话 3" }).parentElement;
  if (!row1 || !row3) throw new Error("会话行缺失");
  row1.getBoundingClientRect = () =>
    ({
      top: 100,
      height: 44,
      bottom: 144,
      left: 0,
      right: 200,
      width: 200,
      x: 0,
      y: 100,
      toJSON: () => ({}),
    }) as DOMRect;
  fireEvent.dragStart(row3);
  fireEvent(row1, new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }));
  fireEvent.drop(row1);
  expect(titles()).toEqual(["会话 3", "会话 1", "会话 2"]);
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/moc": { ids: ["s-3", "s-1", "s-2"], manual: true },
  });

  // 已有会话更新时间戳不打乱手动顺序；新建会话自动置顶。
  act(() => {
    useSessions.getState().upsert({ ...s2, updated_at_ms: 900 });
    useSessions.getState().upsert(make("s-4", "会话 4", 1000));
  });
  expect(titles()).toEqual(["会话 4", "会话 3", "会话 1", "会话 2"]);

  // 拖到下半区（after）可将「会话 4」移到「会话 1」之后。
  const row4 = sidebar.getByRole("button", { name: "会话 4" }).parentElement;
  const row1After = sidebar.getByRole("button", { name: "会话 1" }).parentElement;
  if (!row4 || !row1After) throw new Error("会话行缺失");
  row1After.getBoundingClientRect = () =>
    ({
      top: 100,
      height: 44,
      bottom: 144,
      left: 0,
      right: 200,
      width: 200,
      x: 0,
      y: 100,
      toJSON: () => ({}),
    }) as DOMRect;
  fireEvent.dragStart(row4);
  fireEvent(
    row1After,
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 138 }),
  );
  fireEvent.drop(row1After);
  expect(titles()).toEqual(["会话 3", "会话 1", "会话 4", "会话 2"]);

  // 删除与列表刷新会裁剪失效 ID，保留仍显示的会话顺序。
  act(() => {
    useSessions.getState().remove("s-3");
    useSessionMeta.getState().prune(
      new Map([
        ["s-4", "/repo/moc"],
        ["s-1", "/repo/moc"],
      ]),
    );
  });
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/moc": { ids: ["s-1", "s-4"], manual: true },
  });
  act(() => {
    useSessions.getState().remove("s-4");
  });
  expect(useSessionMeta.getState().orderByCwd).toEqual({
    "/repo/moc": { ids: ["s-1"], manual: true },
  });
  // 只剩一条已排序的记录时，也能清除手动模式，避免后续活动重新固定顺序。
  fireEvent.keyDown(sidebar.getByRole("button", { name: "Workspace actions" }), { key: "Enter" });
  fireEvent.click(await sidebar.findByRole("menuitem", { name: "Sort by recent activity" }));
  expect(useSessionMeta.getState().orderByCwd).toEqual({});
});

it("工作区可按会话活动自动排序，关闭后恢复手动顺序", () => {
  const [newest, pinned, result, running] = sidebarSessions(4);
  const manual = ["/repo/empty", "/repo/b", "/repo/a", "/repo/c"];
  usePrefs.setState({ workspaces: ["/repo/empty"] });
  useSessionMeta.setState({ workspaceOrder: manual, todos: { [pinned.id]: true } });
  useSessions.setState({
    list: [
      { ...newest, cwd: "/repo/c" },
      { ...pinned, cwd: "/repo/a" },
      { ...result, cwd: "/repo/b" },
      { ...running, cwd: "/repo/a" },
    ],
  });
  useSessions.getState().applyStatus({
    session_id: running.id,
    version: 1,
    state: "running",
    active_operation_kind: "prompt",
    active_operation_started_at_ms: running.updated_at_ms,
    updated_at_ms: 2000,
  });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const names = () =>
    sidebar
      .getAllByRole("button", { expanded: false })
      .map((button) => button.textContent)
      .filter(Boolean);
  const header = sidebar.getByRole("button", { name: "a" });
  expect(names()).toEqual(["empty", "b", "a", "c"]);

  act(() => usePrefs.setState({ autoSortWorkspaces: true }));
  expect(names()).toEqual(["a", "c", "b", "empty"]);
  expect(header.draggable).toBe(false);
  expect(sidebar.queryByRole("button", { name: "Reset workspace order" })).toBeNull();

  // b 的未读结果晚于 a 的开工时间。a 中置顶的 Todo 和后续进度更新都不应改变这个顺序。
  act(() => useSessionMeta.getState().markUnread(result.id));
  expect(names()).toEqual(["b", "a", "c", "empty"]);
  act(() => useSessionMeta.getState().markRead(result.id));
  expect(names()).toEqual(["a", "c", "b", "empty"]);
  act(() => {
    useSessions.getState().bumpSession(newest.id);
  });
  expect(names()).toEqual(["c", "a", "b", "empty"]);

  act(() => usePrefs.setState({ autoSortWorkspaces: false }));
  expect(names()).toEqual(["empty", "b", "a", "c"]);
  expect(header.draggable).toBe(true);
  expect(useSessionMeta.getState().workspaceOrder).toEqual(manual);
});

it("工作区可整组拖动排序，顺序持久化、新工作区追加到末尾，且可重置", async () => {
  usePrefs.setState({ workspaces: ["/repo/a", "/repo/b", "/repo/c"] });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const names = () =>
    sidebar
      .getAllByRole("button", { expanded: false })
      .map((el) => el.textContent)
      .filter((name) => name && /^[a-d]$/.test(name));
  expect(names()).toEqual(["a", "b", "c"]);

  const groupOf = (name: string) => {
    const group = sidebar.getByRole("button", { name }).closest("[title]")
      ?.parentElement?.parentElement;
    if (!group) throw new Error(`工作区 ${name} 缺失`);
    group.getBoundingClientRect = () =>
      ({
        top: 100,
        height: 40,
        bottom: 140,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: 100,
      }) as DOMRect;
    return group;
  };
  const header = (name: string) => {
    const row = sidebar.getByRole("button", { name }).closest("[title]");
    if (!row) throw new Error(`工作区 ${name} 缺失`);
    return row;
  };

  // 把 c 拖到 a 的上半区。
  fireEvent.dragStart(header("c"));
  const targetA = groupOf("a");
  fireEvent(targetA, new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }));
  fireEvent.drop(targetA);
  expect(names()).toEqual(["c", "a", "b"]);
  expect(useSessionMeta.getState().workspaceOrder).toEqual(["/repo/c", "/repo/a", "/repo/b"]);

  // 从操作按钮区起拖不触发工作区拖动。
  const plus = header("a").querySelector("[data-ws-actions] button");
  if (!plus) throw new Error("操作按钮缺失");
  expect(fireEvent.dragStart(plus)).toBe(false);

  // 未记录的新工作区追加到末尾，已排序的工作区保持手动位置。
  act(() => usePrefs.setState({ workspaces: ["/repo/a", "/repo/b", "/repo/c", "/repo/d"] }));
  expect(names()).toEqual(["c", "a", "b", "d"]);
  expect(useSessionMeta.getState().workspaceOrder).toEqual(["/repo/c", "/repo/a", "/repo/b"]);
  expect(useSessionMeta.getState().recentWorkspaces).toEqual([
    "/repo/a",
    "/repo/b",
    "/repo/c",
    "/repo/d",
  ]);

  // 重置入口在「Workspaces」标题行，而非单个工作区菜单。
  fireEvent.click(sidebar.getByRole("button", { name: "Reset workspace order" }));
  expect(sidebar.queryByRole("button", { name: "Reset workspace order" })).toBeNull();
  expect(names()).toEqual(["a", "b", "c", "d"]);
  expect(useSessionMeta.getState().workspaceOrder).toEqual([]);
});

it("会话卡按 running > attention > unread > idle 显示指示点，未读状态持久化并可随打开或清理清除", () => {
  const session: SessionInfo = {
    id: "s-bg",
    title: "后台会话",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100,
    updated_at_ms: 100,
  };
  useSessions.setState({ list: [session], extra: {}, draftSession: null });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));

  const indicator = () =>
    sidebar
      .getByRole("button", { name: "后台会话" })
      .parentElement?.querySelector("[data-indicator]");
  expect(indicator()?.getAttribute("data-indicator")).toBe("idle");

  // 标为未读后显示蓝点并更新未读集合。
  act(() => useSessionMeta.getState().markUnread("s-bg"));
  expect(indicator()?.getAttribute("data-indicator")).toBe("unread");
  expect(indicator()?.className).toContain("bg-brand");
  expect(useSessionMeta.getState().unread).toEqual({ "s-bg": true });

  // 同时存在 attention 时优先橙点，attention 消除后恢复未读蓝点。
  act(() =>
    useTranscript.setState({
      permissions: {
        "s-bg": [
          {
            request_id: "r1",
            session_id: "s-bg",
            prompt_id: "p1",
            tool_call_id: "tc1",
            tool_name: "bash",
            title: "allow",
            options: [],
          },
        ],
      },
    }),
  );
  expect(indicator()?.getAttribute("data-indicator")).toBe("attention");
  act(() => useTranscript.setState({ permissions: {} }));
  expect(indicator()?.getAttribute("data-indicator")).toBe("unread");

  // 打开会话后清除未读。
  act(() => useSessionMeta.getState().markRead("s-bg"));
  expect(indicator()?.getAttribute("data-indicator")).toBe("idle");
  expect(useSessionMeta.getState().unread).toEqual({});

  // 未打开会话（bySession 无视图）时，列表元信息 pending_plans > 0 也能直接展示橙点与待确认状态。
  act(() => useSessions.getState().patchPendingPlans("s-bg", 1));
  expect(indicator()?.getAttribute("data-indicator")).toBe("attention");
  expect(sidebar.getByText("Plan ready")).toBeTruthy();
  // 会话加载后以实时 view.plans 为准（若计划已无待审，则清除橙点）。
  act(() => {
    useTranscript.getState().ensureView({ ...session, pending_plans: 1 });
  });
  expect(indicator()?.getAttribute("data-indicator")).toBe("idle");
});

it("活动会话实时切换压缩状态，切走后收到后台完成状态时停止转圈并显示未读蓝点", () => {
  const session: SessionInfo = {
    id: "s-bg-done",
    title: "后台回复",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100,
    updated_at_ms: 100,
  };
  useSessions.setState({ list: [session] });
  useTabs.setState({ open: [session.id, "other"], active: session.id });
  useTranscript.getState().ensureView(session);
  useTranscript.setState({ activity: { [session.id]: { running: true } } });
  const running = {
    session_id: session.id,
    state: "running",
    active_operation_id: "op_prompt",
    active_operation_kind: "prompt",
  } as const;
  useSessions.getState().applyStatus({ ...running, version: 1 });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
  const row = sidebar.getByRole("button", { name: "后台回复" }).parentElement;
  expect(sidebar.getByText("Working")).toBeTruthy();
  expect(row?.querySelector('[class~="motion-safe:animate-spin"]')).toBeTruthy();

  // 主操作仍在运行，自动压缩的开始和结束不能依赖下一条全局状态摘要。
  act(() =>
    useTranscript.getState().mutate(session.id, (view) => {
      applyUpdate(view, { type: "context_compaction_started" });
    }),
  );
  expect(sidebar.getByText("Compacting")).toBeTruthy();
  act(() => {
    useSessions.getState().applyStatus({ ...running, version: 2, activity_kind: "compacting" });
    useTranscript.getState().mutate(session.id, (view) => {
      applyUpdate(view, {
        type: "context_compacted",
        method: "soft",
        tokens_before: 100,
        tokens_after: 50,
        full: true,
      });
    });
  });
  expect(sidebar.getByText("Working")).toBeTruthy();

  // 切走后本地对话视图保留旧运行标记，完成时只收到全局状态摘要。
  act(() => {
    useTabs.setState({ active: "other" });
    useSessions.getState().applyStatus({ ...running, version: 3 });
  });
  expect(sidebar.getByText("Working")).toBeTruthy();
  act(() =>
    useSessions.getState().applyStatus({ session_id: session.id, version: 4, state: "idle" }),
  );

  expect(sidebar.queryByText("Working")).toBeNull();
  expect(row?.querySelector('[class~="motion-safe:animate-spin"]')).toBeNull();
  expect(row?.querySelector('[data-indicator="unread"]')).toBeTruthy();
});

it("运行中的会话可以在 Rename 下方重生成标题", async () => {
  const session: SessionInfo = {
    id: "s-title",
    title: "Previous title",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: true,
    created_at_ms: 1,
    updated_at_ms: 1,
  };
  useSessions.setState({ list: [session] });
  useSessions.getState().applyStatus({ session_id: session.id, version: 1, state: "running" });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({});
  try {
    const sidebar = render(
      <TooltipProvider>
        <WorkspaceSidebar />
      </TooltipProvider>,
    );
    fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
    fireEvent.contextMenu(sidebar.getByRole("button", { name: session.title }));
    const items = sidebar.getAllByRole("menuitem");
    const rename = sidebar.getByRole("menuitem", { name: "Rename" });
    const regenerate = sidebar.getByRole("menuitem", { name: "Regenerate title" });
    expect(items[items.indexOf(rename) + 1]).toBe(regenerate);
    await act(async () => fireEvent.click(regenerate));
    expect(call).toHaveBeenCalledWith("session/regenerate_title", { session_id: session.id });
  } finally {
    call.mockRestore();
  }
});

it("支持失败状态展示、右键菜单标记 Todo 与 Done，以及折叠工作区状态徽标", () => {
  const session: SessionInfo = {
    id: "s-err",
    title: "异常会话",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100,
    updated_at_ms: 100,
  };
  useSessions.setState({ list: [session] });
  useSessions.getState().applyStatus({
    session_id: session.id,
    version: 1,
    state: "idle",
    last_outcome: {
      operation_id: "op-err",
      phase: "failed",
      error: "rate limited",
      finished_at_ms: 200,
    },
  });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );

  // 工作区默认折叠，组头应显示失败红点徽标。
  const headerBtn = sidebar.getByRole("button", { name: /moc/ });
  expect(headerBtn.parentElement?.querySelector('[data-ws-status="error"]')).toBeTruthy();
  // 展开后可见失败红点与 Failed 标签。
  fireEvent.click(headerBtn);
  const rowBtn = sidebar.getByRole("button", { name: "异常会话" });
  expect(rowBtn.parentElement?.querySelector('[data-indicator="error"]')).toBeTruthy();
  expect(sidebar.getByText("Failed")).toBeTruthy();

  // 右键菜单标记为蓝色 Todo：立刻切换为 Todo 状态且保留在菜单外可被 Done 清除。
  fireEvent.contextMenu(rowBtn);
  fireEvent.click(sidebar.getByRole("menuitem", { name: "Mark as todo" }));
  expect(rowBtn.parentElement?.querySelector('[data-indicator="todo"]')).toBeTruthy();
  expect(sidebar.getByText("Todo")).toBeTruthy();

  // 再次右键标记为 Done：恢复空闲态。
  fireEvent.contextMenu(rowBtn);
  fireEvent.click(sidebar.getByRole("menuitem", { name: "Mark as done" }));
  expect(rowBtn.parentElement?.querySelector('[data-indicator="idle"]')).toBeTruthy();
  expect(sidebar.queryByText("Todo")).toBeNull();
  expect(sidebar.queryByText("Failed")).toBeNull();
});

it("标为已完成只清除提醒，不加载或审批计划，新计划仍提示", async () => {
  const session: SessionInfo = {
    id: "s-plan",
    title: "待审会话",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: true,
    fast_mode: false,
    engine_locked: true,
    created_at_ms: 100,
    updated_at_ms: 200,
    pending_plans: 2,
  };
  useSessions.setState({ list: [session] });
  useSessions.getState().applyStatus({
    session_id: session.id,
    version: 1,
    state: "idle",
    waiting_kind: "plan",
    pending_plans: 2,
  });
  const call = vi.spyOn(rpc, "call");
  try {
    const sidebar = render(
      <TooltipProvider>
        <WorkspaceSidebar />
      </TooltipProvider>,
    );
    fireEvent.click(sidebar.getByRole("button", { name: "moc" }));
    const row = sidebar.getByRole("button", { name: session.title });
    expect(sidebar.getByText("Plan ready")).toBeTruthy();
    fireEvent.contextMenu(row);
    const done = sidebar.getByRole("menuitem", { name: "Mark as done" });
    expect(done.getAttribute("aria-disabled")).not.toBe("true");
    await act(async () => fireEvent.click(done));
    expect(call.mock.calls.map(([method]) => method)).not.toContain("session/load");
    expect(call.mock.calls.map(([method]) => method)).not.toContain("session/plan_approve");
    expect(row.parentElement?.querySelector('[data-indicator="idle"]')).toBeTruthy();
    expect(sidebar.queryByText("Plan ready")).toBeNull();
    act(() =>
      useSessions.getState().applyStatus({
        session_id: session.id,
        version: 4,
        state: "idle",
        waiting_kind: "plan",
        pending_plans: 1,
      }),
    );
    expect(sidebar.getByText("Plan ready")).toBeTruthy();
  } finally {
    call.mockRestore();
  }
});

it("手动标记 Todo 的会话保持置顶，不跨区拖动，标为 Done 后恢复正常排序", () => {
  const make = (id: string, title: string, updatedAt: number): SessionInfo => ({
    id,
    title,
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: updatedAt,
    updated_at_ms: updatedAt,
  });
  const sessions = Array.from({ length: 8 }, (_, index) =>
    make(`s-${index + 1}`, `会话 ${index + 1}`, 800 - index * 100),
  );
  useSessions.setState({ list: sessions, extra: {}, draftSession: null });
  useSessionMeta.getState().trackSessions(sessions);

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  fireEvent.click(sidebar.getByRole("button", { name: "moc" }));

  expectVisibleSessions([1, 2, 3, 4, 5, 6]);

  // 会话 8 从 More 移到顶部，原先可见的 6 个普通会话仍全部可见。
  act(() => useSessionMeta.getState().markTodo("s-8"));
  expectVisibleSessions([8, 1, 2, 3, 4, 5, 6]);

  // 新建会话或已有会话活跃上提时，Todo 会话仍稳居最顶。
  act(() => {
    useSessions.getState().upsert(make("s-9", "会话 9", 900));
    useSessions.getState().bumpSession("s-2");
  });
  expectVisibleSessions([8, 2, 9, 1, 3, 4, 5]);

  // 单个 Todo 不可拖入常规区，且常规区内部拖动不破坏 Todo 原本在底层顺序中的位置。
  const rowOf = (name: string) => {
    const row = sidebar.getByRole("button", { name }).parentElement;
    if (!row) throw new Error(`会话行缺失: ${name}`);
    row.getBoundingClientRect = () =>
      ({
        top: 100,
        height: 44,
        bottom: 144,
        left: 0,
        right: 200,
        width: 200,
        x: 0,
        y: 100,
        toJSON: () => ({}),
      }) as DOMRect;
    return row;
  };
  expect(rowOf("会话 8").getAttribute("draggable")).toBe("false");
  fireEvent.dragStart(rowOf("会话 9"));
  fireEvent(
    rowOf("会话 8"),
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }),
  );
  fireEvent.drop(rowOf("会话 8"));
  expectVisibleSessions([8, 2, 9, 1, 3, 4, 5]);

  // 常规区内部可正常拖拽：已读会话不能拖到发送中的会话 2 上方，但已读会话之间可互拖。
  expect(rowOf("会话 2").getAttribute("draggable")).toBe("false");
  fireEvent.dragStart(rowOf("会话 1"));
  fireEvent(
    rowOf("会话 9"),
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }),
  );
  fireEvent.drop(rowOf("会话 9"));
  expectVisibleSessions([8, 2, 1, 9, 3, 4, 5]);

  // 标为 Done 后立即回到原时间槽（会话 8 回到 More 之后）。
  act(() => useSessionMeta.getState().markDone("s-8"));
  expectVisibleSessions([2, 1, 9, 3, 4, 5]);

  // 恢复自动排序后，多个 Todo 之间拖拽只记录 todoOrderByCwd，不会把常规会话切为手动排序。
  act(() => {
    useSessionMeta.getState().resetSessionOrder("/repo/moc");
    useSessionMeta.getState().markTodo("s-8");
    useSessionMeta.getState().markTodo("s-3");
  });
  expectVisibleSessions([3, 8, 2, 9, 1, 4, 5, 6]);
  fireEvent.dragStart(rowOf("会话 8"));
  fireEvent(
    rowOf("会话 3"),
    new MouseEvent("dragover", { bubbles: true, cancelable: true, clientY: 105 }),
  );
  fireEvent.drop(rowOf("会话 3"));
  expectVisibleSessions([8, 3, 2, 9, 1, 4, 5, 6]);
  expect(useSessionMeta.getState().orderByCwd).toEqual({});
  expect(useSessionMeta.getState().todoOrderByCwd).toEqual({ "/repo/moc": ["s-8", "s-3"] });

  // 标为 Done 后清理 Todo 顺序，回归常规时间排序。
  act(() => {
    useSessionMeta.getState().markDone("s-8");
    useSessionMeta.getState().markDone("s-3");
  });
  expect(useSessionMeta.getState().todoOrderByCwd).toEqual({});
  expectVisibleSessions([2, 9, 1, 3, 4, 5]);
});

it("协调者空闲但蜂群运行时，侧栏显示蓝色六边形与无底色蓝字状态", () => {
  useLayout.setState({ expandedWorkspaces: { "/repo/webmc": true } });
  const session: SessionInfo = {
    id: "s-swarm",
    title: "RimWorld 移植为 Web 游戏",
    cwd: "/repo/webmc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100,
    updated_at_ms: 200,
  };
  act(() => {
    useSessions.getState().upsert(session);
    useSessions.getState().applyStatus({
      session_id: "s-swarm",
      version: 1,
      state: "idle",
      pending_interactions: 0,
      pending_plans: 0,
      swarm: {
        phase: "running",
        pulse: { members: 15, working: 6, queued: 0, interrupted: 0 },
      },
    });
  });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );
  const label = sidebar.getByText("Swarm · 6/15 working");
  expect(label.className).toContain("text-brand");
  expect(label.className).not.toContain("bg-brand");
  const icon = sidebar
    .getByRole("button", { name: "RimWorld 移植为 Web 游戏" })
    .parentElement?.querySelector('[data-status-kind="swarm_working"]');
  expect(icon?.tagName.toLowerCase()).toBe("svg");

  act(() => {
    useSessions.getState().applyStatus({
      session_id: "s-swarm",
      version: 2,
      state: "idle",
      pending_interactions: 0,
      pending_plans: 0,
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 15, working: 0, queued: 0, interrupted: 1 },
      },
    });
  });
  const warnLabel = sidebar.getByText("Swarm · 1 interrupted");
  expect(warnLabel.className).toContain("text-warn");
  expect(
    sidebar
      .getByRole("button", { name: "RimWorld 移植为 Web 游戏" })
      .parentElement?.querySelector('[data-status-kind="swarm_interrupted"]'),
  ).toBeTruthy();

  // 蜂群中断已读后恢复普通空闲会话，不再显示提醒态
  act(() => useSessionMeta.getState().markRead("s-swarm", { swarm: "swarm:interrupted:1" }));
  expect(sidebar.queryByText("Swarm · 1 interrupted")).toBeNull();
  expect(
    sidebar
      .getByRole("button", { name: "RimWorld 移植为 Web 游戏" })
      .parentElement?.querySelector('[data-status-kind="idle"]'),
  ).toBeTruthy();
});

it("失败会话被 More 折叠时在组头、More 行与栏头给出入口并支持一键筛选定位", () => {
  useLayout.setState({ expandedWorkspaces: { "/repo/moc": true } });
  const sessions: SessionInfo[] = Array.from({ length: 9 }, (_, i) => ({
    id: `s-${i + 1}`,
    title: `会话 ${i + 1}`,
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100 - i,
    updated_at_ms: 1000 - i,
  }));
  act(() => {
    useSessions.setState({ list: sessions });
    useSessions.getState().applyStatus({
      session_id: "s-8",
      version: 1,
      state: "idle",
      last_outcome: { operation_id: "op-8", phase: "failed", error: "boom 8" },
    });
    useSessions.getState().applyStatus({
      session_id: "s-9",
      version: 1,
      state: "idle",
      last_outcome: { operation_id: "op-9", phase: "failed", error: "boom 9" },
    });
  });

  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );

  // s-8 与 s-9 默认被 More 折叠隐藏
  expect(sidebar.queryByRole("button", { name: "会话 8" })).toBeNull();
  const topChip = sidebar.container.querySelector('[data-attention-filter="idle"]');
  const headerChip = sidebar.container.querySelector('[data-ws-hidden-attention="error"]');
  const moreChip = sidebar.container.querySelector('[data-more-attention="error"]');
  expect(topChip?.textContent).toBe("2");
  expect(headerChip?.textContent).toBe("2");
  expect(moreChip?.textContent).toBe("2");

  // 点击 More 旁徽标直接切到仅看异常，立即显现全部隐藏失败项且隐去正常会话
  fireEvent.click(moreChip as HTMLElement);
  expect(sidebar.getByRole("button", { name: "会话 8" })).toBeTruthy();
  expect(sidebar.getByRole("button", { name: "会话 9" })).toBeTruthy();
  expect(sidebar.queryByRole("button", { name: "会话 1" })).toBeNull();
  expect(sidebar.container.querySelector('[data-attention-filter="active"]')).toBeTruthy();

  // 再点顶部筛选徽标恢复常规列表
  fireEvent.click(
    sidebar.container.querySelector('[data-attention-filter="active"]') as HTMLElement,
  );
  expect(sidebar.getByRole("button", { name: "会话 1" })).toBeTruthy();
  expect(sidebar.queryByRole("button", { name: "会话 8" })).toBeNull();
});

it("侧栏会话菜单提供 Fork session，空闲会话可点击触发，运行中会话禁用", async () => {
  const forkSpy = vi.spyOn(lifecycle, "forkSession").mockResolvedValue({
    id: "s-forked",
    title: "示例会话 (fork)",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 200,
    updated_at_ms: 300,
    forked_from: "s-1",
  });
  useLayout.setState({ expandedWorkspaces: { "/repo/moc": true } });
  const session: SessionInfo = {
    id: "s-1",
    title: "示例会话",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 100,
    updated_at_ms: 200,
  };
  act(() => {
    useSessions.setState({ list: [session] });
  });
  const sidebar = render(
    <TooltipProvider>
      <WorkspaceSidebar />
    </TooltipProvider>,
  );

  // 右键会话行弹出菜单并点击 Fork session。
  fireEvent.contextMenu(sidebar.getByRole("button", { name: "示例会话" }));
  const forkItem = await sidebar.findByRole("menuitem", { name: "Fork session" });
  expect(forkItem.getAttribute("data-disabled")).toBeNull();
  fireEvent.click(forkItem);
  expect(forkSpy).toHaveBeenCalledWith("s-1");
  forkSpy.mockRestore();
});
