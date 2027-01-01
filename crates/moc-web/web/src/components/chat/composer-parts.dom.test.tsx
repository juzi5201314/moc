import { undo } from "@codemirror/commands";
import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { Popover, PopoverAnchor } from "@/components/ui/popover";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { commandToken, sessionCommandContext } from "@/lib/slash";
import { createView } from "@/lib/transcript-model";
import type { SessionInfo, TodoItem } from "@/protocol/types";
import type { PendingItem } from "@/store/composer";
import { useConnection } from "@/store/connection";
import * as lifecycle from "@/store/lifecycle";
import { invalidatePermissions, usePermissions } from "@/store/permissions";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { ComposerEditor } from "./composer-editor";
import {
  ComposerStatus,
  PendingList,
  SessionOptions,
  ShellModeNotice,
  type Suggestion,
  SuggestionMenu,
} from "./composer-parts";

afterEach(() => {
  cleanup();
  invalidatePermissions();
  vi.unstubAllGlobals();
  useConnection.setState({ server: null });
  useTranscript.getState().drop("todo-session");
});

it("命令范围只认开头的已知命令、别名和插件命令", () => {
  const commands = [
    { name: "help", description: "帮助", aliases: ["h"] },
    { name: "deploy", description: "插件", plugin: "demo" },
  ];
  for (const [text, token] of [
    ["  /help 参数 /help", "/help"],
    ["/h 参数", "/h"],
    ["/deploy 参数", "/deploy"],
    ["/unknown 参数", null],
    ["//foo", null],
    ["普通文本 /help", null],
    ["", null],
  ] as const) {
    const range = commandToken(text, commands);
    expect(range ? text.slice(range.start, range.end) : null).toBe(token);
  }
});

it("当前权限不在服务端候选中时不显示该模式或误选 Full", () => {
  useSessions.setState({
    draftSession: {
      cwd: "/foreign",
      engine: "standard",
      autonomy: "default",
      plan: false,
      fast: false,
    },
  });
  usePermissions.setState({
    byKey: {
      "cwd:/foreign": {
        options: {
          version: "foreign",
          current: "workspace",
          default_mode: "workspace",
          modes: [{ mode: "full", available: true, protections: [] }],
        },
      },
    },
  });
  try {
    const view = render(<SessionOptions sessionId="draft-session" />);
    const trigger = view.getByRole("button");
    expect(trigger.textContent).not.toMatch(/Workspace|Full access/);
    fireEvent.keyDown(trigger, { key: "Enter" });
    expect(view.queryByText("Workspace")).toBeNull();
    expect(view.queryByRole("switch")).toBeNull();
    expect(view.getByRole("menuitem", { name: /Full access/ })).toBeTruthy();
  } finally {
    act(() => {
      usePermissions.setState({ byKey: {} });
      useSessions.setState({ draftSession: null });
    });
  }
});
it("仅选中 Full access 时显示 YOLO，切换不收起菜单，也不触发整行选择", async () => {
  const draft = {
    cwd: "/repo",
    engine: "standard",
    autonomy: "default",
    plan: false,
    fast: false,
  } as const;
  const setPermission = vi
    .spyOn(lifecycle, "setSessionPermission")
    .mockImplementation(async (_, permission) => {
      useSessions.setState({ draftSession: { ...draft, permission } });
    });
  try {
    useSessions.setState({ draftSession: draft });
    expect(sessionCommandContext("draft-session").permission).toBe("workspace");
    usePermissions.setState({
      byKey: {
        "cwd:/repo": {
          options: {
            version: "policy",
            default_mode: "workspace",
            current: "workspace",
            modes: (["full", "yolo", "workspace", "workspace_only"] as const).map((mode) => ({
              mode,
              available: true,
              protections: [],
            })),
          },
        },
      },
    });
    const view = render(<SessionOptions sessionId="draft-session" />);
    const trigger = view.getByRole("button");
    expect(trigger.textContent).toContain("Workspace");
    expect(sessionCommandContext("draft-session").permission).toBe("workspace");
    const openMenu = () => fireEvent.keyDown(trigger, { key: "Enter" });
    openMenu();
    const full = view.getByRole("menuitem", { name: /Full access/ });
    expect(view.queryByRole("switch", { name: "YOLO" })).toBeNull();
    expect(view.getByRole("switch").getAttribute("aria-checked")).toBe("false");
    fireEvent.click(full);
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    openMenu();
    const toggle = view.getByRole("switch", { name: "YOLO" });
    expect(toggle.getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    expect(setPermission).toHaveBeenCalledTimes(2);
    expect(setPermission).toHaveBeenLastCalledWith("draft-session", "yolo");
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(trigger.textContent).toContain("YOLO");
    expect(sessionCommandContext("draft-session").permission).toBe("yolo");
    fireEvent.keyDown(toggle, { key: "Enter" });
    expect(setPermission).toHaveBeenLastCalledWith("draft-session", "full");
    expect(view.getByRole("switch").getAttribute("aria-checked")).toBe("false");
    fireEvent.click(toggle);
    fireEvent.click(view.getByRole("menuitem", { name: /^Workspace/ }));
    expect(setPermission).toHaveBeenLastCalledWith("draft-session", "workspace");
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    openMenu();
    const strict = view.getByRole("switch");
    fireEvent.click(strict);
    expect(setPermission).toHaveBeenLastCalledWith("draft-session", "workspace_only");
    expect(strict.getAttribute("aria-checked")).toBe("true");
    expect(view.getByRole("menuitem", { name: /Full access/ })).toBeTruthy();
    expect(view.queryByRole("menuitem", { name: /Landlock/ })).toBeNull();
    expect(view.queryByRole("switch", { name: "YOLO" })).toBeNull();
    fireEvent.keyDown(view.getByRole("menu"), { key: "Escape" });
  } finally {
    setPermission.mockRestore();
    act(() => useSessions.setState({ draftSession: null }));
  }
});

it("手机会话选项在同一菜单内切换，返回原项并保留引擎锁定状态", async () => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  const id = "todo-session";
  const session = createView({
    id,
    title: "test",
    cwd: "/repo",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: true,
    created_at_ms: 0,
    updated_at_ms: 0,
  });
  useTranscript.setState({ bySession: { [id]: session } });
  usePermissions.setState({
    byKey: {
      [`id:${id}`]: {
        options: {
          version: "policy",
          default_mode: "workspace",
          current: "workspace",
          modes: [{ mode: "workspace", available: true, protections: [] }],
        },
      },
    },
  });
  const select = vi.spyOn(lifecycle, "setSessionAutonomy").mockResolvedValue(undefined);
  try {
    const view = render(<SessionOptions sessionId={id} />);
    const trigger = view.getByRole("button");
    const item = (name: RegExp) => view.getByRole("menuitem", { name });
    fireEvent.keyDown(trigger, { key: "Enter" });
    fireEvent.click(item(/^Autonomy/));
    expect(view.getAllByRole("menu")).toHaveLength(1);
    expect(view.queryByText("Permission")).toBeNull();
    fireEvent.keyDown(item(/^Don't ask/), { key: "Escape" });
    expect(document.activeElement).toBe(item(/^Autonomy/));
    fireEvent.keyDown(item(/^Engine/), { key: "ArrowRight" });
    expect(item(/^PTC/).getAttribute("aria-disabled")).toBe("true");
    fireEvent.click(item(/^Back/));
    expect(document.activeElement).toBe(item(/^Engine/));
    fireEvent.click(item(/^Autonomy/));
    fireEvent.click(item(/^Don't ask/));
    expect(select).toHaveBeenCalledWith(id, "dont_ask");
    await waitFor(() => expect(document.activeElement).toBe(trigger));
    fireEvent.keyDown(trigger, { key: "Enter" });
    expect(view.getByText("Permission")).toBeTruthy();
  } finally {
    select.mockRestore();
  }
});
it("手动命令在非 full 权限下提示例外，普通文本和 full 模式不显示额外警告", async () => {
  const original = useI18n.getState().locale;
  const view = render(<ShellModeNotice text="" />);
  try {
    for (const locale of ["zh", "en"] as const) {
      act(() => useI18n.setState({ locale }));
      const hint =
        locale === "zh"
          ? "手动命令不受沙盒限制，将以 full 权限运行。"
          : "Manual commands bypass the sandbox and run with full access.";
      for (const permission of [
        undefined,
        "full",
        "yolo",
        "workspace",
        "workspace_only",
      ] as const) {
        for (const text of ["!echo ok", "!!echo ok", "ordinary", ""]) {
          view.rerender(<ShellModeNotice text={text} permission={permission} />);
          await waitFor(() => {
            expect(Boolean(view.queryByText(hint))).toBe(
              text.startsWith("!") &&
                (permission === "workspace" || permission === "workspace_only"),
            );
            if (!text.startsWith("!")) expect(view.container.textContent).toBe("");
          });
        }
      }
    }
  } finally {
    useI18n.setState({ locale: original });
  }
});

it("Git Bash 启动建议优先于随机提示，关闭或进入设置后不再展示", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  const server = {
    protocol_version: "1.0",
    server: { name: "moc-core", version: "0.0.0" },
    tips: ["Random tip"],
  };
  useConnection.setState({
    server: { ...server, startup_tip: { action: "install_git_bash", message: "Install Git Bash" } },
  });
  const view = render(
    <TooltipProvider>
      <ComposerStatus sessionId="draft-session" todos={[]} />
    </TooltipProvider>,
  );
  expect(view.queryByText("Random tip")).toBeNull();
  expect(view.getByRole("link", { name: "Git for Windows" }).getAttribute("href")).toBe(
    "https://gitforwindows.org/",
  );
  fireEvent.click(view.getByRole("button", { name: "Close" }));
  expect(view.getByText("Random tip")).toBeTruthy();
  expect(useConnection.getState().server?.startup_tip).toBeNull();

  const { settings } = useUi.getState();
  try {
    act(() => {
      useConnection.setState({
        server: { ...server, startup_tip: { action: "open_shell_settings", message: "Switch" } },
      });
    });
    fireEvent.click(view.getByRole("button", { name: "Settings" }));
    expect(useUi.getState().settings).toEqual({ open: true, section: "tools" });
    expect(view.queryByText("Switch")).toBeNull();
  } finally {
    useUi.setState({ settings });
  }
});

it("空闲态 tips 末尾提供刷新按钮，点击随机切到不同条目；仅 1 条时不显示按钮", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  const tips = ["Tip alpha", "Tip beta", "Tip gamma"];
  useConnection.setState({
    server: {
      protocol_version: "1.0",
      server: { name: "moc-core", version: "0.0.0" },
      tips,
    },
  });

  const view = render(
    <TooltipProvider>
      <ComposerStatus sessionId="draft-session" todos={[]} />
    </TooltipProvider>,
  );

  const button = view.getByRole("button", { name: "Next tip" });
  const currentTip = () => tips.find((item) => view.queryByText(item) !== null);
  let prev = currentTip();
  expect(prev).toBeDefined();

  // 连续点击多次，每次都必须切到不同于当前的一条。
  for (let i = 0; i < 6; i += 1) {
    fireEvent.click(button);
    const next = currentTip();
    expect(next).toBeDefined();
    expect(next).not.toBe(prev);
    prev = next;
  }

  // 只有一条 tip 时不显示无意义的刷新按钮。
  act(() => {
    useConnection.setState({
      server: {
        protocol_version: "1.0",
        server: { name: "moc-core", version: "0.0.0" },
        tips: ["Only tip"],
      },
    });
  });
  expect(view.queryByRole("button", { name: "Next tip" })).toBeNull();
});

it("进行中 todo 在折叠态与展开态突出显示，仅运行中旋转，超长时启用渐隐滚屏", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  const info: SessionInfo = {
    id: "todo-session",
    title: "todo",
    cwd: "/repo/moc",
    model: "p/m",
    engine: "standard",
    autonomy: "default",
    permission: "workspace",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
  const sessionView = createView(info);
  sessionView.running = true;
  useTranscript.setState({ bySession: { [info.id]: sessionView } });

  const longTask = "超长进行中任务文案用于验证溢出渐隐与悬停平移";
  const todos: TodoItem[] = [
    { task: "已完成项", status: "completed" },
    { task: longTask, status: "in_progress" },
    { task: "待开始项", status: "pending" },
  ];

  // 模拟折叠态文案宽度超出容器，验证溢出测量生效。
  const origClientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientWidth");
  const origOffsetWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetWidth");
  Object.defineProperty(HTMLElement.prototype, "clientWidth", {
    configurable: true,
    get() {
      return this.getAttribute?.("title") === longTask ? 100 : 0;
    },
  });
  Object.defineProperty(HTMLElement.prototype, "offsetWidth", {
    configurable: true,
    get() {
      return this.textContent === longTask ? 260 : 0;
    },
  });

  try {
    const rendered = render(
      <TooltipProvider>
        <ComposerStatus sessionId={info.id} todos={todos} />
      </TooltipProvider>,
    );

    const toggle = rendered.getByRole("button", { name: /Tasks/ });
    const spinner = toggle.querySelector("svg.text-brand");
    expect(spinner?.classList.contains("animate-spin")).toBe(true);

    // 折叠态进行中文案提亮且溢出时启用渐隐与滚屏偏移变量。
    const lineOuter = rendered.getByTitle(longTask);
    expect(lineOuter.className).toContain("text-foreground");
    expect(lineOuter.className).toContain("mask-r-from-");
    const lineInner = lineOuter.firstElementChild as HTMLElement;
    expect(lineInner.style.getPropertyValue("--scroll-shift")).toBe("-160px");

    // 展开后三态视觉分层：进行中加粗高亮、待办次级色、已完成删除线。
    fireEvent.click(toggle);
    expect(rendered.getByText(longTask).className).toContain("font-medium");
    expect(rendered.getByText(longTask).className).toContain("text-foreground");
    expect(rendered.getByText("待开始项").className).toContain("text-muted-foreground");
    expect(rendered.getByText("已完成项").className).toContain("line-through");

    // 会话停止后，未关闭的 in_progress 图标停止旋转但保持品牌色。
    act(() => {
      useTranscript.getState().mutate(info.id, (draft) => {
        draft.running = false;
      });
    });
    const idleSpinners = rendered.container.querySelectorAll("svg.text-brand");
    expect(idleSpinners.length).toBeGreaterThan(0);
    for (const icon of idleSpinners) {
      expect(icon.classList.contains("animate-spin")).toBe(false);
    }

    // 全部完成时行首图标切为完成态绿色图标。
    rendered.rerender(
      <TooltipProvider>
        <ComposerStatus sessionId={info.id} todos={[{ task: "全部完成", status: "completed" }]} />
      </TooltipProvider>,
    );
    expect(toggle.querySelector("svg.text-success")).toBeTruthy();
  } finally {
    if (origClientWidth) {
      Object.defineProperty(HTMLElement.prototype, "clientWidth", origClientWidth);
    } else {
      Reflect.deleteProperty(HTMLElement.prototype, "clientWidth");
    }
    if (origOffsetWidth) {
      Object.defineProperty(HTMLElement.prototype, "offsetWidth", origOffsetWidth);
    } else {
      Reflect.deleteProperty(HTMLElement.prototype, "offsetWidth");
    }
  }
});

const SAMPLE_SUGGESTIONS: Suggestion[] = [
  {
    key: "/debuginfo",
    title: "/debuginfo",
    detail: "查看工具调用统计",
  },
  {
    key: "/goal",
    title: "/goal",
    hint: "[<objective>|edit <objective>|pause|resume|clear]",
    detail: "查看或设置 session 目标，开启后自动续跑直至完成或停止",
    source: "builtin-demo",
  },
];

function SuggestionMenuHarness({
  side = "top",
  active = 0,
  items = SAMPLE_SUGGESTIONS,
  onOpenChange,
}: {
  side?: "top" | "bottom";
  active?: number;
  items?: Suggestion[];
  onOpenChange?: (open: boolean) => void;
}) {
  const inputRef = useRef<HTMLDivElement>(null);
  return (
    <Popover open onOpenChange={onOpenChange}>
      <PopoverAnchor asChild>
        <div ref={inputRef}>input</div>
      </PopoverAnchor>
      <SuggestionMenu
        id="test-suggestions"
        side={side}
        heading="Commands"
        items={items}
        active={active}
        onPick={vi.fn()}
        onHover={vi.fn()}
        inputRef={inputRef}
      />
    </Popover>
  );
}

it("补全详情在宽屏下以独立侧边浮层展示当前高亮项，不叠放其余项撑高主列表", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = vi.fn();
  const originalWidth = window.innerWidth;
  Object.defineProperty(window, "innerWidth", { configurable: true, value: 1280 });

  try {
    const onOpenChange = vi.fn();
    const view = render(<SuggestionMenuHarness active={0} onOpenChange={onOpenChange} />);
    const listbox = view.getByRole("listbox", { name: "Commands" });
    const detail = await view.findByRole("note");

    // 详情卡在主浮层之外，且仅渲染当前高亮项，不含其余项的长参数/说明。
    expect(listbox.parentElement?.contains(detail)).toBe(false);
    expect(detail.dataset.placement).toBe("side");
    expect(detail.textContent).toContain("/debuginfo");
    expect(detail.textContent).toContain("查看工具调用统计");
    expect(detail.textContent).not.toContain("pause|resume|clear");

    // 切换到长参数项后，完整参数语法、说明与来源都在侧边卡展示。
    view.rerender(<SuggestionMenuHarness active={1} onOpenChange={onOpenChange} />);
    const updatedDetail = await view.findByRole("note");
    expect(updatedDetail.textContent).toContain("/goal");
    expect(updatedDetail.textContent).toContain(
      "[<objective>|edit <objective>|pause|resume|clear]",
    );
    expect(updatedDetail.textContent).toContain("builtin-demo");
    expect(updatedDetail.textContent).not.toContain("查看工具调用统计");

    // 在侧边详情卡内按下指针不算外部点击，不关闭主菜单。
    fireEvent.pointerDown(updatedDetail);
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  } finally {
    HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: originalWidth });
  }
});

it("补全详情在窄视口自动降级为远离输入框一端的内嵌栏，避免列表位移", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const originalScrollIntoView = HTMLElement.prototype.scrollIntoView;
  HTMLElement.prototype.scrollIntoView = vi.fn();
  const originalWidth = window.innerWidth;
  const originalHeight = window.innerHeight;
  Object.defineProperty(window, "innerWidth", { configurable: true, value: 380 });
  Object.defineProperty(window, "innerHeight", { configurable: true, value: 900 });
  Object.defineProperty(document.documentElement, "clientWidth", {
    configurable: true,
    value: 380,
  });
  Object.defineProperty(document.documentElement, "clientHeight", {
    configurable: true,
    value: 900,
  });
  const originalRect = HTMLElement.prototype.getBoundingClientRect;
  let anchorTop = 620;
  const rectSpy = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      const slot = this.getAttribute("data-slot");
      if (slot === "popover-anchor") {
        return new DOMRect(14, anchorTop, 352, 40);
      }
      if (slot === "popover-content") {
        return new DOMRect(14, anchorTop === 620 ? 396 : 124, 352, 220);
      }
      return originalRect.call(this);
    });

  try {
    const view = render(<SuggestionMenuHarness side="top" active={1} />);
    const listbox = view.getByRole("listbox", { name: "Commands" });
    const topDetail = await view.findByRole("note");
    expect(topDetail.dataset.placement).toBe("inline-top");
    // 向上弹出时详情在列表之前（顶部），避免高度变化推挤列表。
    expect(topDetail.compareDocumentPosition(listbox) & Node.DOCUMENT_POSITION_FOLLOWING).not.toBe(
      0,
    );

    anchorTop = 80;
    view.rerender(<SuggestionMenuHarness side="bottom" active={1} />);
    await waitFor(() => {
      const bottomDetail = view.getByRole("note");
      expect(bottomDetail.dataset.placement).toBe("inline-bottom");
      // 向下弹出时详情在列表之后（底部）。
      expect(
        listbox.compareDocumentPosition(bottomDetail) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).not.toBe(0);
    });
  } finally {
    rectSpy.mockRestore();
    HTMLElement.prototype.scrollIntoView = originalScrollIntoView;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: originalWidth });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: originalHeight });
    Reflect.deleteProperty(document.documentElement, "clientWidth");
    Reflect.deleteProperty(document.documentElement, "clientHeight");
  }
});

it("待发队列按单复数计数、区分投递图标，仅多条排队项可拖动且移除固定在最右", () => {
  const mkItem = (
    key: string,
    kind: PendingItem["kind"],
    extra: Partial<PendingItem> = {},
  ): PendingItem => ({
    key,
    kind,
    text: key,
    images: [],
    files: [],
    ...extra,
  });

  const onRemove = vi.fn();
  const onEdit = vi.fn();
  const onSendNow = vi.fn();
  const onMove = vi.fn();

  // 单条排队项：单数计数，不可拖动。
  const single = [mkItem("q1", "queue")];
  const view = render(
    <TooltipProvider>
      <PendingList
        items={single}
        onRemove={onRemove}
        onEdit={onEdit}
        onSendNow={onSendNow}
        onMove={onMove}
      />
    </TooltipProvider>,
  );
  expect(view.getByText("1 message queued")).toBeTruthy();
  const singleRow = view.getByRole("listitem");
  expect(singleRow.draggable).toBe(false);
  expect(singleRow.querySelector('[role="img"][aria-label="Queue"]')).toBeTruthy();

  // 混排 steer（未分配 id）、ask 与 queue：复数计数，仅多条 queue 可拖动，steer 标品牌色且撤回禁用。
  const mixed = [
    mkItem("s1", "steer"),
    mkItem("a1", "queue", { mode: "ask" }),
    mkItem("q2", "queue"),
  ];
  view.rerender(
    <TooltipProvider>
      <PendingList
        items={mixed}
        onRemove={onRemove}
        onEdit={onEdit}
        onSendNow={onSendNow}
        onMove={onMove}
      />
    </TooltipProvider>,
  );
  expect(view.getByText("3 messages queued")).toBeTruthy();

  const rows = view.getAllByRole("listitem");
  expect(rows[0].draggable).toBe(false);
  expect(rows[1].draggable).toBe(true);
  expect(rows[2].draggable).toBe(true);

  const steerIcon = rows[0].querySelector('[role="img"][aria-label="Steer"]');
  expect(steerIcon?.getAttribute("class")).toContain("text-brand");
  expect(rows[1].querySelector('[role="img"][aria-label="Ask"]')).toBeTruthy();
  expect(rows[2].querySelector('[role="img"][aria-label="Queue"]')).toBeTruthy();

  // 按钮顺序：排队项为 Edit / Send now / Dequeue，补充项仅保留最右 Unsteer 且未分配 id 时禁用。
  const steerButtons = Array.from(rows[0].querySelectorAll("button"));
  expect(steerButtons.map((btn) => btn.getAttribute("aria-label"))).toEqual(["Unsteer"]);
  expect(steerButtons[0].disabled).toBe(true);

  const queueButtons = Array.from(rows[1].querySelectorAll("button"));
  expect(queueButtons.map((btn) => btn.getAttribute("aria-label"))).toEqual([
    "Edit",
    "Send now",
    "Dequeue",
  ]);

  // 拖动 q2 经过 steer 不重排，拖到 a1 上半区时移到下标 1。
  const dataTransfer = { setData: vi.fn(), effectAllowed: "", dropEffect: "" };
  fireEvent.dragStart(rows[2], { dataTransfer });
  fireEvent.dragOver(rows[0], { dataTransfer, clientY: 0 });
  expect(onMove).not.toHaveBeenCalled();

  vi.spyOn(rows[1], "getBoundingClientRect").mockReturnValue(new DOMRect(0, 100, 300, 36));
  fireEvent.dragOver(rows[1], { dataTransfer, clientY: 105 });
  expect(onMove).toHaveBeenCalledWith("q2", 1);
  fireEvent.dragEnd(rows[2]);
});

it("输入框占位文案把反引号按键组合渲染为不拆行键帽，并同步 aria-placeholder", () => {
  const noop = vi.fn();
  const baseProps = {
    value: "",
    chips: [],
    minHeight: 64,
    maxHeight: 200,
    attributes: { "aria-label": "Send message" },
    onChange: noop,
    onCursor: noop,
    onKeyDown: () => false,
    onPaste: () => false,
    onCopy: () => false,
  };

  const view = render(
    <ComposerEditor
      {...baseProps}
      placeholder="Interrupt and send, or press `Ctrl+Enter` to queue"
    />,
  );

  const content = view.container.querySelector(".cm-content");
  const desktop = view.container.querySelector<HTMLElement>(".moc-composer-input");
  expect(desktop?.style.getPropertyValue("--composer-max-height")).not.toContain("3lh");
  expect(content?.getAttribute("aria-placeholder")).toBe(
    "Interrupt and send, or press Ctrl+Enter to queue",
  );
  const kbds = Array.from(view.container.querySelectorAll(".cm-placeholder kbd"));
  expect(kbds.map((el) => el.textContent)).toEqual(["Ctrl", "↵"]);
  expect(kbds[0].parentElement?.className).toContain("whitespace-nowrap");

  // 切回无反引号占位文案后，键帽移除且 aria-placeholder 同步更新。
  view.rerender(<ComposerEditor {...baseProps} placeholder="Plain placeholder" />);
  expect(view.container.querySelectorAll(".cm-placeholder kbd")).toHaveLength(0);
  expect(content?.getAttribute("aria-placeholder")).toBe("Plain placeholder");
});

function editorProps() {
  return {
    chips: [],
    placeholder: "",
    minHeight: 64,
    maxHeight: 200,
    attributes: { "aria-label": "Send message" },
    onChange: vi.fn(),
    onCursor: vi.fn(),
    onKeyDown: () => false,
    onPaste: () => false,
    onCopy: () => false,
  };
}

it("手机输入框按实际折行显示悬浮图标，展开不改选区，切换或清空草稿后收起", () => {
  vi.stubGlobal("matchMedia", () => ({
    matches: true,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
  let resize: (height: number) => void;
  vi.stubGlobal(
    "ResizeObserver",
    class {
      callback: ResizeObserverCallback;
      constructor(callback: ResizeObserverCallback) {
        this.callback = callback;
      }
      observe(target: Element) {
        if (!target.classList.contains("cm-content")) return;
        resize = (height) => {
          const contentRect = new DOMRect(0, 0, 300, height);
          this.callback([{ target, contentRect } as ResizeObserverEntry], this);
        };
      }
      disconnect() {}
      unobserve() {}
    },
  );
  const props = { ...editorProps(), value: "自动折行的长草稿" };
  const view = render(<ComposerEditor {...props} draftKey="a" />);
  const content = view.getByRole("textbox");
  content.style.lineHeight = "24px";
  const cm = EditorView.findFromDOM(content) as EditorView;
  const maxHeight = () => cm.dom.parentElement?.style.getPropertyValue("--composer-max-height");
  act(() => resize(72));
  expect(view.queryByRole("button")).toBeNull();
  expect(maxHeight()).toContain("3lh");
  act(() => resize(96));
  const toggle = view.getByRole("button");
  act(() => cm.dispatch({ selection: { anchor: 2, head: 4 } }));
  expect(fireEvent.pointerDown(toggle)).toBe(false);
  fireEvent.click(toggle);
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(maxHeight()).not.toContain("3lh");
  expect(cm.state.selection.main).toMatchObject({ anchor: 2, head: 4 });
  fireEvent.click(toggle);
  expect(maxHeight()).toContain("3lh");
  fireEvent.click(toggle);
  act(() => resize(72));
  expect(view.queryByRole("button")).toBeNull();
  act(() => resize(96));
  expect(maxHeight()).toContain("3lh");
  fireEvent.click(view.getByRole("button"));
  view.rerender(<ComposerEditor {...props} draftKey="b" />);
  expect(maxHeight()).toContain("3lh");
  fireEvent.click(view.getByRole("button"));
  view.rerender(<ComposerEditor {...props} draftKey="b" value="" />);
  expect(view.queryByRole("button")).toBeNull();
  expect(maxHeight()).toContain("3lh");
});

it("切换 draftKey 时复用同一 CodeMirror 视图节点，同时隔离撤销栈", () => {
  const baseProps = editorProps();
  const view = render(<ComposerEditor {...baseProps} draftKey="ses-a" value="草稿 A" />);
  const editorDom = view.container.querySelector<HTMLElement>(".cm-editor");
  expect(editorDom).not.toBeNull();

  // 在草稿 A 内产生可撤销历史。
  view.rerender(<ComposerEditor {...baseProps} draftKey="ses-a" value="草稿 A 补充" />);
  const cmBefore = EditorView.findFromDOM(editorDom as HTMLElement);
  expect(cmBefore?.state.doc.toString()).toBe("草稿 A 补充");

  // 切换到草稿 B：保留同一 .cm-editor DOM 节点，但撤销不会回退到草稿 A。
  view.rerender(<ComposerEditor {...baseProps} draftKey="ses-b" value="草稿 B" />);
  expect(view.container.querySelector(".cm-editor")).toBe(editorDom);
  const cmAfter = EditorView.findFromDOM(editorDom as HTMLElement);
  expect(cmAfter).toBe(cmBefore);
  expect(cmAfter?.state.doc.toString()).toBe("草稿 B");

  act(() => {
    if (cmAfter) undo(cmAfter);
  });
  expect(cmAfter?.state.doc.toString()).toBe("草稿 B");
});

it("受控输入回传时复用编辑状态，切换草稿仍能添加和清除引用与行内提示", () => {
  const props = editorProps();
  const view = render(<ComposerEditor {...props} draftKey="a" value="" />);
  const editor = view.container.querySelector<HTMLElement>(".cm-editor");
  const cm = editor && EditorView.findFromDOM(editor);
  if (!cm) throw new Error("未挂载输入框");
  act(() => cm.dispatch({ changes: { from: 0, insert: "输入" }, userEvent: "input.type" }));
  const typed = cm.state;
  view.rerender(<ComposerEditor {...props} draftKey="a" value="输入" />);
  expect(cm.state === typed).toBe(true);

  view.rerender(
    <ComposerEditor
      {...props}
      draftKey="b"
      value="/ask "
      chips={[{ from: 0, to: 4, chip: { kind: "command", label: "提问" } }]}
      ghostHint="补充问题"
    />,
  );
  expect(view.getByText("提问")).toBeTruthy();
  expect(view.getByText("补充问题")).toBeTruthy();
  view.rerender(<ComposerEditor {...props} draftKey="b" value="/ask " />);
  expect(view.queryByText("提问")).toBeNull();
  expect(view.queryByText("补充问题")).toBeNull();
  expect(cm.state.doc.toString()).toBe("/ask ");
  expect(props.onChange).toHaveBeenCalledTimes(1);
});
