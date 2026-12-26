import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { MotionConfig } from "motion/react";
import { useRef } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { RefChip } from "@/components/common/ref-chip";
import { Popover, PopoverAnchor } from "@/components/ui/popover";
import { TooltipProvider } from "@/components/ui/tooltip";
import {
  buildCommandEntries,
  type CommandContext,
  parseCommandChip,
  resolveStage2,
  type SubmenuAction,
} from "@/lib/command-params";
import { useI18n } from "@/lib/i18n";
import type { SlashCommand } from "@/lib/slash";
import { createView } from "@/lib/transcript-model";
import { useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { CommandChipEditor } from "./command-chip-editor";
import { CommandArgMenu, CommandMenu, CommandParamHint } from "./command-menu";
import { ComposerBar } from "./composer-bar";

beforeEach(() => {
  useI18n.setState({ locale: "en" });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const SAMPLE_COMMANDS: SlashCommand[] = [
  {
    name: "export",
    description: "将当前 session 历史脱敏导出为 Markdown",
    group: "session",
    needsSession: true,
    availableDuringTask: true,
    usage: "[path]",
    params: [
      {
        name: "path",
        kind: "path",
        required: false,
        description: "自定义保存路径，不覆盖已有文件",
        placeholder: "例如 ./notes/session.md",
        defaultBehavior: "保存到默认路径并自动下载 Markdown",
      },
    ],
  },
  {
    name: "goal",
    description: "管理 session 目标",
    group: "session",
    needsSession: false,
    availableDuringTask: true,
    usage: "[<objective>|edit <objective>|pause|resume|clear]",
    params: [
      {
        name: "objective",
        kind: "choice",
        required: false,
        acceptsText: true,
        description: "输入新目标或选择子命令",
        defaultBehavior: "查看当前目标",
        choices: [
          {
            value: "edit",
            description: "修改当前目标原文",
            params: [
              {
                name: "objective",
                kind: "text",
                required: true,
                description: "替换后的目标原文",
              },
            ],
          },
          { value: "pause", description: "暂停自动续跑" },
        ],
      },
    ],
  },
  {
    name: "ask",
    description: "只读问答",
    group: "mode",
    needsSession: false,
    availableDuringTask: true,
    usage: "<question>",
    params: [
      {
        name: "question",
        kind: "text",
        required: true,
        description: "只读提问内容",
        placeholder: "输入只读问题…",
      },
    ],
  },
];

const CTX: CommandContext = {
  isDraft: true,
  promptRunning: false,
  skillsWorking: false,
};

function stubBrowserEnv(width: number) {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  HTMLElement.prototype.scrollIntoView = vi.fn();
  Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
}

function CommandMenuHarness({
  active = 1,
  focusPane = "list",
  subActive = -1,
  onPickCommand = vi.fn(),
  onPickSubAction = vi.fn(),
}: {
  active?: number;
  focusPane?: "list" | "sub";
  subActive?: number;
  onPickCommand?: (index: number) => void;
  onPickSubAction?: (action: SubmenuAction) => void;
}) {
  const inputRef = useRef<HTMLDivElement>(null);
  const entries = buildCommandEntries("/", SAMPLE_COMMANDS, undefined, CTX);
  return (
    <Popover open>
      <PopoverAnchor asChild>
        <div ref={inputRef}>input</div>
      </PopoverAnchor>
      <CommandMenu
        id="cmd-menu-test"
        side="top"
        entries={entries}
        active={active}
        focusPane={focusPane}
        subActive={subActive}
        ctx={CTX}
        onPickCommand={onPickCommand}
        onHoverCommand={vi.fn()}
        onPickSubAction={onPickSubAction}
        onHoverSubAction={vi.fn()}
        inputRef={inputRef}
      />
    </Popover>
  );
}

it("一级列表分组且不显示原始 BNF 语法，二级菜单支持点击填入并展示不可用原因", async () => {
  stubBrowserEnv(1280);
  const onPickSubAction = vi.fn();
  const view = render(<CommandMenuHarness active={1} onPickSubAction={onPickSubAction} />);

  const listbox = view.getByRole("listbox", { name: "Commands" });
  expect(listbox.textContent).toContain("Session");
  expect(listbox.textContent).toContain("Modes & Engine");
  // 一级菜单彻底移除原始 BNF 串与行尾 Required/Optional 徽标。
  expect(listbox.textContent).not.toContain("pause|resume|clear");
  expect(listbox.textContent).not.toContain("[path]");
  expect(listbox.textContent).not.toContain("Required");
  expect(listbox.textContent).not.toContain("Optional");

  // 高亮 /goal 时右侧二级面板渲染可点击的子命令项，自由文本入口不重复展示参数名与 Required。
  const detail = await view.findByRole("region", { name: "/goal" });
  expect(detail.dataset.placement).toBe("side");
  const textEntry = view.getByRole("menuitem", { name: /<objective>/ });
  expect(textEntry.textContent).not.toContain("Required");
  fireEvent.click(view.getByRole("menuitem", { name: /pause/ }));
  expect(onPickSubAction).toHaveBeenCalledWith(
    expect.objectContaining({ fillText: "/goal pause", closeMenu: true }),
  );

  // 切换到草稿态不可用的 /export，二级卡展示结构化参数与不可用原因。
  view.rerender(<CommandMenuHarness active={0} onPickSubAction={onPickSubAction} />);
  const exportDetail = await view.findByRole("region", { name: "/export" });
  expect(exportDetail.textContent).toContain("Optional");
  expect(exportDetail.textContent).toContain("保存到默认路径并自动下载 Markdown");
  expect(exportDetail.textContent).toContain("Requires an active session");
});

function Stage2Harness({
  onPick,
  onDismiss = vi.fn(),
}: {
  onPick: (index: number) => void;
  onDismiss?: () => void;
}) {
  const inputRef = useRef<HTMLDivElement>(null);
  const choicesState = resolveStage2("/goal ", 6, SAMPLE_COMMANDS, undefined, CTX);
  const hintState = resolveStage2("/ask ", 5, SAMPLE_COMMANDS, undefined, CTX);
  return (
    <>
      <Popover open>
        <PopoverAnchor asChild>
          <div ref={inputRef}>input</div>
        </PopoverAnchor>
        {choicesState?.kind === "choices" && (
          <CommandArgMenu
            id="arg-test"
            side="top"
            state={choicesState}
            active={0}
            onPick={onPick}
            onHover={vi.fn()}
            inputRef={inputRef}
          />
        )}
      </Popover>
      {hintState?.kind === "hint" && (
        <CommandParamHint state={hintState} missingError onDismiss={onDismiss} />
      )}
    </>
  );
}

it("阶段二参数浮层与内联必填报错提示渲染清晰且支持关闭", () => {
  stubBrowserEnv(1280);
  const onPick = vi.fn();
  const onDismiss = vi.fn();

  const view = render(<Stage2Harness onPick={onPick} onDismiss={onDismiss} />);
  fireEvent.click(view.getByRole("option", { name: /edit/ }));
  expect(onPick).toHaveBeenCalledWith(0);

  const hint = view.getByRole("status");
  expect(hint.textContent).toContain("Required");
  expect(hint.textContent).toContain("Enter required parameter question");
  fireEvent.click(view.getByRole("button", { name: /Dismiss parameter hint/ }));
  expect(onDismiss).toHaveBeenCalledTimes(1);
});

function SwarmArgHarness({
  command,
  onPick,
}: {
  command: SlashCommand;
  onPick: (index: number) => void;
}) {
  const inputRef = useRef<HTMLDivElement>(null);
  const state = resolveStage2("/swarm ", 7, [command], undefined, CTX);
  return (
    <Popover open>
      <PopoverAnchor asChild>
        <div ref={inputRef}>input</div>
      </PopoverAnchor>
      {state?.kind === "choices" && (
        <CommandArgMenu
          id="swarm-arg-test"
          side="bottom"
          state={state}
          active={-1}
          onPick={onPick}
          onHover={vi.fn()}
          inputRef={inputRef}
        />
      )}
    </Popover>
  );
}

it("阶段二置灰不可用子命令展示原因且拒绝点击，非法命令胶囊带 invalid 语义态", () => {
  stubBrowserEnv(1280);
  const swarmCmd: SlashCommand = {
    name: "swarm",
    description: "Manage swarm",
    group: "agents",
    needsSession: false,
    availableDuringTask: true,
    params: [
      {
        name: "task",
        kind: "choice",
        required: false,
        acceptsText: true,
        description: "Start a swarm or control the active one",
        defaultBehavior: "Open swarm board",
        defaultRequires: ["swarm_present"],
        textConflicts: ["plan_active"],
        choices: [{ value: "off", description: "Exit swarm", requires: ["swarm_active"] }],
      },
    ],
  };
  const onPick = vi.fn();
  const argView = render(<SwarmArgHarness command={swarmCmd} onPick={onPick} />);
  const offOption = argView.getByRole("option", { name: /off/ }) as HTMLButtonElement;
  expect(offOption.disabled).toBe(true);
  expect(offOption.textContent).toContain("No active swarm");
  fireEvent.click(offOption);
  expect(onPick).not.toHaveBeenCalled();
  argView.unmount();

  const invalidChipView = render(
    <TooltipProvider>
      <RefChip
        chip={{
          kind: "command",
          label: "swarm",
          args: ["off"],
          detail: "No active swarm",
          tone: "invalid",
        }}
      />
    </TooltipProvider>,
  );
  const invalidEl = invalidChipView.container.querySelector('[data-tone="invalid"]');
  expect(invalidEl).not.toBeNull();
  expect(invalidEl?.className).toContain("text-destructive");
});

it("命令胶囊同块渲染非自然语言参数，点开浮层可切换子命令并编辑数值参数", () => {
  stubBrowserEnv(1280);
  const loopCmd: SlashCommand = {
    name: "loop",
    description: "重复执行命令",
    usage: "<count> <command>",
    plugin: "demo",
  };
  const allCommands = [...SAMPLE_COMMANDS, loopCmd];
  const onChipClick = vi.fn();
  const anchor = document.createElement("div");

  // 胶囊内分层展示命令名与非自然语言参数，且支持点击。
  const chipView = render(
    <TooltipProvider>
      <RefChip
        chip={{ kind: "command", label: "loop", args: ["3"], interactive: true }}
        onClick={onChipClick}
      />
    </TooltipProvider>,
  );
  const chipButton = chipView.getByRole("button");
  expect(chipButton.textContent).toBe("loop3");
  expect(chipButton.querySelector('[data-slot="ref-chip-args"]')?.textContent).toBe("3");
  fireEvent.click(chipButton);
  expect(onChipClick).toHaveBeenCalledTimes(1);
  chipView.unmount();

  // 子命令编辑：`/goal pause` 切换为 `edit` 自动保留尾随空格待填目标。
  const goalParsed = parseCommandChip("/goal pause", allCommands, CTX);
  if (!goalParsed) throw new Error("expected /goal pause to parse");
  const onGoalApply = vi.fn();
  const goalView = render(
    <CommandChipEditor
      open
      side="top"
      parsed={goalParsed}
      text="/goal pause"
      ctx={CTX}
      getAnchorElement={() => anchor}
      onApply={onGoalApply}
      onClose={vi.fn()}
    />,
  );
  fireEvent.click(goalView.getByRole("menuitemradio", { name: /edit/ }));
  expect(onGoalApply).toHaveBeenCalledWith("/goal edit ", 11, true, true);
  goalView.unmount();

  // 数值参数编辑：`/loop 3 echo pong` 改 `3` 为 `5` 并校验非法数字。
  const loopParsed = parseCommandChip("/loop 3 echo pong", allCommands, CTX);
  if (!loopParsed) throw new Error("expected /loop 3 echo pong to parse");
  const onLoopApply = vi.fn();
  const loopView = render(
    <CommandChipEditor
      open
      side="top"
      parsed={loopParsed}
      text="/loop 3 echo pong"
      ctx={CTX}
      getAnchorElement={() => anchor}
      onApply={onLoopApply}
      onClose={vi.fn()}
    />,
  );
  const countInput = loopView.getByLabelText("count") as HTMLInputElement;
  expect(countInput.value).toBe("3");
  fireEvent.change(countInput, { target: { value: "abc" } });
  fireEvent.keyDown(countInput, { key: "Enter" });
  expect(onLoopApply).not.toHaveBeenCalled();
  expect(loopView.getByRole("dialog").textContent).toContain("Enter a valid number");

  fireEvent.change(countInput, { target: { value: "5" } });
  fireEvent.keyDown(countInput, { key: "Enter" });
  expect(onLoopApply).toHaveBeenCalledWith("/loop 5 echo pong", 17, true, true);
});

it("在 ComposerBar 中输入 / 打开命令补全不会触发无限重渲染", () => {
  stubBrowserEnv(1280);
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  const sessionId = "slash-repro-session";
  useTranscript.setState((state) => ({
    ...state,
    bySession: {
      ...state.bySession,
      [sessionId]: createView({
        id: sessionId,
        title: "Slash test",
        cwd: "/tmp/demo",
        model: "gpt-test",
        engine: "standard",
        engine_locked: false,
        permission: "workspace",
        autonomy: "default",
        plan_active: false,
        created_at_ms: 0,
        updated_at_ms: 0,
      }),
    },
    asks: { ...state.asks, [sessionId]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "help",
        description: "Show help",
        aliases: [],
        params: [],
        usage: "",
        group: "session",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: true,
      },
    ],
  }));

  try {
    useComposer.getState().setText(sessionId, "/");
    const view = render(
      <TooltipProvider>
        <ComposerBar sessionId={sessionId} />
      </TooltipProvider>,
    );
    const listbox = view.getByRole("listbox", { name: "Commands" });
    expect(listbox.textContent).toContain("/help");

    // 继续输入并清空，确认补全切换与退场期间都不会触发重渲染异常。
    act(() => useComposer.getState().setText(sessionId, "/h"));
    expect(view.getByRole("listbox", { name: "Commands" }).textContent).toContain("/help");
    act(() => useComposer.getState().setText(sessionId, ""));
  } finally {
    useComposer.setState({ drafts: {}, pending: {} });
    useTranscript.setState((state) => {
      const bySession = { ...state.bySession };
      const asks = { ...state.asks };
      delete bySession[sessionId];
      delete asks[sessionId];
      return { ...state, bySession, asks };
    });
  }
});

it("ComposerBar 内联参数提示在输入自由正文时自动收起，点击关闭后同命令路径不再复活", () => {
  stubBrowserEnv(1280);
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  const sessionId = "inline-hint-session";
  useTranscript.setState((state) => ({
    ...state,
    bySession: {
      ...state.bySession,
      [sessionId]: createView({
        id: sessionId,
        title: "Hint test",
        cwd: "/tmp/demo",
        model: "gpt-test",
        engine: "standard",
        engine_locked: false,
        permission: "workspace",
        autonomy: "default",
        plan_active: false,
        created_at_ms: 0,
        updated_at_ms: 0,
      }),
    },
    asks: { ...state.asks, [sessionId]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "ask",
        description: "Read-only question",
        aliases: [],
        usage: "<question>",
        group: "mode",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: true,
        params: [
          {
            name: "question",
            kind: "text",
            required: true,
            description: "Read-only question text",
          },
        ],
      },
      {
        name: "swarm",
        description: "Manage swarm",
        aliases: [],
        usage: "[<task>|off]",
        group: "agents",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: false,
        params: [
          {
            name: "task",
            kind: "choice",
            required: false,
            acceptsText: true,
            description: "Task for swarm",
            defaultBehavior: "Open swarm board",
            defaultRequires: ["swarm_present"],
            textConflicts: ["plan_active"],
            choices: [{ value: "off", description: "Exit swarm", requires: ["swarm_active"] }],
          },
        ],
      },
    ],
  }));

  const hasHint = (container: HTMLElement) =>
    container.querySelector('[data-slot="command-param-hint"]') !== null;

  try {
    useComposer.getState().setText(sessionId, "/ask ");
    const view = render(
      <MotionConfig reducedMotion="always">
        <TooltipProvider>
          <ComposerBar sessionId={sessionId} inline />
        </TooltipProvider>
      </MotionConfig>,
    );
    // 空参数时内联提示条展开，且位于输入框卡片内部（不悬浮遮挡底部工具栏）。
    expect(hasHint(view.container)).toBe(true);

    // 输入自由文本后自动收起。
    act(() => useComposer.getState().setText(sessionId, "/ask hello world"));
    expect(hasHint(view.container)).toBe(false);

    // 回到 `/ask ` 点 × 关闭后，同命令路径继续编辑不再复活。
    act(() => useComposer.getState().setText(sessionId, "/ask "));
    expect(hasHint(view.container)).toBe(true);
    fireEvent.click(view.getByRole("button", { name: /Dismiss parameter hint/ }));
    expect(hasHint(view.container)).toBe(false);
    act(() => useComposer.getState().setText(sessionId, "/ask  "));
    expect(hasHint(view.container)).toBe(false);
    view.unmount();

    // 重新挂载 `/swarm dwfwdw`（光标在末尾）：混合命令输入自由文本时不弹提示条。
    useComposer.getState().setText(sessionId, "/swarm dwfwdw");
    const swarmView = render(
      <MotionConfig reducedMotion="always">
        <TooltipProvider>
          <ComposerBar sessionId={sessionId} inline />
        </TooltipProvider>
      </MotionConfig>,
    );
    expect(hasHint(swarmView.container)).toBe(false);
  } finally {
    useComposer.setState({ drafts: {}, pending: {} });
    useTranscript.setState((state) => {
      const bySession = { ...state.bySession };
      const asks = { ...state.asks };
      delete bySession[sessionId];
      delete asks[sessionId];
      return { ...state, bySession, asks };
    });
  }
});

it("ComposerBar 已有正文时可直接输入 /swarm 前置命令，输入 /help 就地执行并保留正文", () => {
  stubBrowserEnv(1280);
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  const sessionId = "hoist-command-session";
  useTranscript.setState((state) => ({
    ...state,
    bySession: {
      ...state.bySession,
      [sessionId]: createView({
        id: sessionId,
        title: "Hoist test",
        cwd: "/tmp/demo",
        model: "gpt-test",
        engine: "standard",
        engine_locked: false,
        permission: "workspace",
        autonomy: "default",
        plan_active: false,
        created_at_ms: 0,
        updated_at_ms: 0,
      }),
    },
    asks: { ...state.asks, [sessionId]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "swarm",
        description: "Manage swarm",
        aliases: [],
        usage: "[<task>|off]",
        group: "session",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: false,
        params: [
          {
            name: "task",
            kind: "choice",
            required: false,
            acceptsText: true,
            description: "Start swarm",
            defaultBehavior: "Open swarm board",
            defaultRequires: ["swarm_present"],
            choices: [{ value: "off", description: "Exit swarm", requires: ["swarm_active"] }],
          },
        ],
      },
      {
        name: "help",
        description: "Show help",
        aliases: [],
        usage: "",
        group: "ui",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: true,
        params: [],
      },
      {
        name: "new",
        description: "New session",
        aliases: [],
        usage: "",
        group: "session",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: false,
        params: [],
      },
    ],
  }));

  try {
    useComposer.getState().setText(sessionId, "帮我重构 auth 模块 /sw");
    const view = render(
      <MotionConfig reducedMotion="always">
        <TooltipProvider>
          <ComposerBar sessionId={sessionId} inline />
        </TooltipProvider>
      </MotionConfig>,
    );
    const swarmOption = view.getByRole("option", { name: /\/swarm/ });
    fireEvent.click(swarmOption);
    expect(useComposer.getState().drafts[sessionId]?.text).toBe("/swarm 帮我重构 auth 模块");

    // 无参只读命令 `/help` 在有正文时就地执行，剥离 `/he` 且保留原正文。
    act(() => useComposer.getState().setText(sessionId, "检查这段代码 /he"));
    const helpOption = view.getByRole("option", { name: /\/help/ });
    fireEvent.click(helpOption);
    expect(useComposer.getState().drafts[sessionId]?.text).toBe("检查这段代码");

    // 会破坏草稿的 `/new` 在有正文时置灰，点击不清空草稿。
    act(() => useComposer.getState().setText(sessionId, "检查这段代码 /ne"));
    const newOption = view.getByRole("option", { name: /\/new/ });
    expect(newOption.getAttribute("aria-disabled")).toBe("true");
  } finally {
    useComposer.setState({ drafts: {}, pending: {} });
    useTranscript.setState((state) => {
      const bySession = { ...state.bySession };
      const asks = { ...state.asks };
      delete bySession[sessionId];
      delete asks[sessionId];
      return { ...state, bySession, asks };
    });
  }
});

it("ComposerBar 方案 C：/us 回车展开 /usage 并保持无高亮，/usage 精确回车直达，Default 行可点击", async () => {
  stubBrowserEnv(1280);
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  const sessionId = "usage-option-c-session";
  useTranscript.setState((state) => ({
    ...state,
    bySession: {
      ...state.bySession,
      [sessionId]: createView({
        id: sessionId,
        title: "Usage test",
        cwd: "/tmp/demo",
        model: "gpt-test",
        engine: "standard",
        engine_locked: false,
        permission: "workspace",
        autonomy: "default",
        plan_active: false,
        created_at_ms: 0,
        updated_at_ms: 0,
      }),
    },
    asks: { ...state.asks, [sessionId]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "usage",
        description: "Show usage or manage pricing",
        aliases: [],
        usage: "[pricing|refresh [source]]",
        group: "context",
        needsSession: true,
        availableDuringTask: true,
        availableInSide: true,
        params: [
          {
            name: "action",
            kind: "choice",
            required: false,
            description: "Usage action",
            defaultBehavior: "Open current session usage details",
            choices: [
              { value: "pricing", description: "Open pricing settings" },
              { value: "refresh", description: "Refresh pricing sources" },
            ],
          },
        ],
      },
    ],
  }));
  useUi.setState({ statusPopover: null });

  try {
    useComposer.getState().setText(sessionId, "/us");
    const view = render(
      <MotionConfig reducedMotion="always">
        <TooltipProvider>
          <ComposerBar sessionId={sessionId} inline />
        </TooltipProvider>
      </MotionConfig>,
    );
    let editor: HTMLElement | null = null;
    await waitFor(() => {
      editor = view.container.querySelector(".cm-content") as HTMLElement | null;
      expect(editor).not.toBeNull();
    });
    if (!editor) throw new Error("expected .cm-content");

    // 1. 模糊输入 `/us` 按 Enter：展开 `/usage ` 并打开参数菜单，但子命令均未选中。
    fireEvent.keyDown(editor, { key: "Enter" });
    expect(useComposer.getState().drafts[sessionId]?.text).toBe("/usage ");
    const pricingOpt = view.getByRole("option", { name: /^pricing/ });
    const refreshOpt = view.getByRole("option", { name: /^refresh/ });
    expect(pricingOpt.getAttribute("aria-selected")).toBe("false");
    expect(refreshOpt.getAttribute("aria-selected")).toBe("false");
    const defaultBtn = document.querySelector(
      '[data-slot="command-default-action"]',
    ) as HTMLButtonElement;
    expect(defaultBtn).not.toBeNull();
    expect(defaultBtn.textContent).toContain("Enter ↵");

    // 2. ↓ 高亮首项后再 ↑ 退回无高亮；再按 Enter 直接执行默认 `/usage` 打开用量浮层。
    fireEvent.keyDown(editor, { key: "ArrowDown" });
    expect(view.getByRole("option", { name: /^pricing/ }).getAttribute("aria-selected")).toBe(
      "true",
    );
    fireEvent.keyDown(editor, { key: "ArrowUp" });
    expect(view.getByRole("option", { name: /^pricing/ }).getAttribute("aria-selected")).toBe(
      "false",
    );
    fireEvent.keyDown(editor, { key: "Enter" });
    expect(useUi.getState().statusPopover).toEqual({ sessionId, kind: "usage" });
    expect(useComposer.getState().drafts[sessionId]?.text ?? "").toBe("");

    // 3. 精确输入 `/usage` 按 Enter 一步直达默认；进入 `/usage ` 后点击 Default 同样直达。
    useUi.setState({ statusPopover: null });
    act(() => useComposer.getState().setText(sessionId, "/usage"));
    fireEvent.keyDown(editor, { key: "Enter" });
    expect(useUi.getState().statusPopover).toEqual({ sessionId, kind: "usage" });

    useUi.setState({ statusPopover: null });
    act(() => useComposer.getState().setText(sessionId, "/usage "));
    fireEvent.click(
      document.querySelector('[data-slot="command-default-action"]') as HTMLButtonElement,
    );
    expect(useUi.getState().statusPopover).toEqual({ sessionId, kind: "usage" });
  } finally {
    useUi.setState({ statusPopover: null });
    useComposer.setState({ drafts: {}, pending: {} });
    useTranscript.setState((state) => {
      const bySession = { ...state.bySession };
      const asks = { ...state.asks };
      delete bySession[sessionId];
      delete asks[sessionId];
      return { ...state, bySession, asks };
    });
  }
});
