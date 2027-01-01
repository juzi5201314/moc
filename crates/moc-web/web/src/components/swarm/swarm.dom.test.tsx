import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ComposerBar } from "@/components/chat/composer-bar";
import { SessionStatusPopover } from "@/components/chat/session-status-popover";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { findModelRefLabels, renameModelInDoc, renameProviderInDoc } from "@/lib/settings-doc";
import { applyUpdate, createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type {
  SessionInfo,
  SwarmBoard,
  SwarmMember,
  SwarmMessage,
  SwarmSummary,
} from "@/protocol/types";
import * as actions from "@/store/actions";
import { runSessionCleanups } from "@/store/session-cleanup";
import {
  beginAttach,
  commitAttach,
  resetSubscriptionsForTest,
  useSubscriptions,
} from "@/store/subscriptions";
import { useTranscript } from "@/store/transcript";
import { historyAfter, useHistory } from "./data";
import { Messages } from "./messages";
import {
  buildThreads,
  groupOverlapWarnings,
  parseEvidence,
  parseMemberReason,
} from "./overview-parts";
import { cleanPostSnippet, memberTaskTitle, parseBriefPost, plainPreview } from "./post-body";
import { buildIndex, countAt } from "./replay";
import SwarmPanel from "./swarm-panel";
import { SwarmBreakdown, UsagePage } from "./usage";

const summary: SwarmSummary = {
  root_id: "test",
  swarm_id: "a",
  head: 0,
  revision: 12,
  version: 3,
  phase: "pending",
  title: "验收",
  automatic: false,
  paused: false,
};
const author: SwarmMember = {
  name: "author",
  kind: "execute",
  brief: "检查共享目录的写入范围",
  group: "parser",
  model: "demo/a:high",
  source: "settings",
  recruiter: "coordinator",
  acceptance: "tests",
  dependencies: "AST",
  writes: ["parser.rs"],
  channels: [],
  status: "waiting",
  suspended: false,
  steps: 0,
  tokens: 0,
  posts: 0,
  unread: 0,
  waiting_since: 0,
  processed: 0,
  mentions_only: true,
};
const board: SwarmBoard = {
  summary,
  members: [{ ...author, name: "coordinator", brief: "", kind: null, session_id: "test" }, author],
  max_members: 16,
  models: {},
  goal: "验收",
  channels: [{ name: "main", archived: false }],
  decisions: [],
  warnings: [],
};
const initialLang = useI18n.getState().locale;
afterEach(() => {
  cleanup();
  runSessionCleanups("test");
  vi.restoreAllMocks();
  useI18n.setState({ locale: initialLang });
});

function openDropdown(trigger: HTMLElement) {
  fireEvent.pointerDown(trigger, { button: 0, ctrlKey: false });
}

it("观察者能核查完整简报，但不能操作名单或换模", async () => {
  useI18n.setState({ locale: "zh" });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ board, read_only: true });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect((await view.findAllByText(author.brief)).length).toBeGreaterThan(0);
  expect(view.queryByRole("button", { name: "Approve" })).toBeNull();
  expect(view.queryByRole("button", { name: /Model|Set by kind/ })).toBeNull();
  expect(call.mock.calls.map(([m]) => m)).toEqual(["swarm/view"]);
});

it("打开与关闭看板不触发开工；重连显示原版本，并锁定重复确认", async () => {
  useI18n.setState({ locale: "zh" });
  const draft = { ...board, model_roles: ["role:explore"], models: { execute: "role:explore" } };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: draft, read_only: false };
    if (method === "swarm/control") return new Promise(() => {});
    throw new Error(method);
  });
  const panel = () =>
    render(
      <TooltipProvider>
        <SwarmPanel sessionId="test" />
      </TooltipProvider>,
    );
  const first = panel();
  expect((await first.findAllByText(author.brief)).length).toBeGreaterThan(0);
  const byKind = first.getByRole("button", { name: "Set by kind · Execute" });
  expect(byKind.textContent).toContain("Follow Explore");
  expect(first.getByRole("button", { name: "Model · author" })).toBeTruthy();
  first.unmount();
  expect(call.mock.calls.map(([m]) => m)).toEqual(["swarm/view"]);
  const second = panel();
  const approve = await second.findByRole("button", { name: "Approve" });
  fireEvent.click(approve);
  fireEvent.click(approve);
  await waitFor(() => expect(call).toHaveBeenCalledTimes(3));
  expect(call).toHaveBeenLastCalledWith("swarm/control", {
    session_id: "test",
    swarm_id: "a",
    version: 3,
    action: { type: "approve" },
  });
});

it("蜂群实时中断后主会话空闲即显示 Resume，关闭后仅新中断重新提示", async () => {
  const previous = useTranscript.getState().bySession;
  const session = createView({ id: "test", model: "demo/a", cwd: "/tmp" } as SessionInfo);
  const retry = vi.spyOn(actions, "retrySession").mockResolvedValue(undefined);
  const update = (revision: number, interrupted: number) =>
    act(() => {
      useTranscript.getState().mutate("test", (view) => {
        applyUpdate(view, {
          type: "swarm_changed",
          summary: {
            ...summary,
            phase: "running",
            revision,
            pulse: { members: 3, working: 0, queued: 0, interrupted },
          },
        });
      });
    });
  applyUpdate(session, { type: "prompt_started", prompt_id: "p", model: "demo/a", at_ms: 0 });
  useTranscript.setState({ bySession: { ...previous, test: session } });
  const ui = render(<ComposerBar sessionId="test" />, { wrapper: TooltipProvider });
  try {
    const resume = () => ui.queryByRole("button", { name: "Resume" });
    update(1, 1);
    expect(resume()).toBeNull();
    await act(async () => {
      useTranscript.getState().mutate("test", (view) => {
        applyUpdate(view, {
          type: "prompt_finished",
          prompt_id: "p",
          message: { role: "Assistant", content: [] },
          finish_reason: "Stop",
          usage: { input_tokens: 0, output_tokens: 0 },
        });
      });
    });
    expect(resume()).toBeTruthy();
    fireEvent.click(ui.getByRole("button", { name: "Dismiss" }));
    update(2, 1);
    await waitFor(() => expect(resume()).toBeNull());
    update(3, 2);
    expect(ui.getByText(/Swarm · 2 interrupted/)).toBeTruthy();
    update(4, 1);
    expect(ui.getByText(/Swarm · 1 interrupted/)).toBeTruthy();
    fireEvent.click(ui.getByRole("button", { name: "Resume" }));
    expect(retry).toHaveBeenCalledExactlyOnceWith("test");
    update(5, 0);
    await waitFor(() => expect(resume()).toBeNull());
  } finally {
    ui.unmount();
    useTranscript.setState({ bySession: previous });
  }
});

it("会话同步后状态条与蜂群共用在途请求，切页复用缓存，连续提交只补拉最新用量", async () => {
  vi.useFakeTimers();
  const previous = useTranscript.getState().bySession;
  const session = createView({ id: "test", model: "demo/a", cwd: "" } as SessionInfo);
  session.swarm = summary;
  useTranscript.setState({ bySession: { ...previous, test: session } });
  useSubscriptions.setState({ syncing: { test: true } });
  const pending = Promise.withResolvers<unknown>();
  const total = { calls: 1, input_tokens: 10_000_000_000, output_tokens: 20, active_ms: 1000 };
  const usage = { total, models: [], swarm: { swarm_id: "a", total, members: [] } };
  const call = vi.spyOn(rpc, "call").mockReturnValueOnce(pending.promise).mockResolvedValue(usage);
  const panel = (show: boolean) => (
    <TooltipProvider>
      <SessionStatusPopover sessionId="test" />
      {show && <UsagePage board={board} />}
    </TooltipProvider>
  );
  const ui = render(panel(true));
  try {
    expect(call).not.toHaveBeenCalled();
    act(() => {
      useTranscript.getState().mutate("test", (view) => {
        view.context = { total_tokens: 15, context_window: 100, sections: [] };
      });
      useSubscriptions.setState({ syncing: {} });
    });
    expect(call).toHaveBeenCalledExactlyOnceWith("session/usage", { session_id: "test" });
    ui.rerender(panel(false));
    ui.rerender(panel(true));
    expect(call).toHaveBeenCalledTimes(1);
    const advance = (ms: number) =>
      act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    const commit = (revision: number) =>
      act(() => {
        useTranscript.getState().mutate("test", (view) => {
          view.swarm = { ...summary, revision };
        });
      });
    commit(13);
    await act(async () => pending.resolve(usage));
    expect(ui.getByText("20.0 tps")).toBeTruthy();
    ui.rerender(panel(false));
    ui.rerender(panel(true));
    expect(ui.getByText("10B tokens")).toBeTruthy();
    await advance(1_000);
    commit(14);
    await advance(499);
    expect(call).toHaveBeenCalledTimes(1);
    await advance(1);
    expect(call).toHaveBeenCalledTimes(2);
    fireEvent.click(ui.getByRole("button", { name: "Refresh" }));
    expect(call).toHaveBeenCalledTimes(3);
    await advance(1_500);
    expect(call).toHaveBeenCalledTimes(3);
  } finally {
    ui.unmount();
    useTranscript.setState({ bySession: previous });
    useSubscriptions.setState({ syncing: {} });
    vi.useRealTimers();
  }
});

it("蜂群费用按成员汇总，明细按需展开并在排序后跟随成员", () => {
  const row = {
    model: "demo/a",
    input_tokens: 10_000_000_000,
    output_tokens: 0,
    calls: 1,
    active_ms: 500,
    pricing: { input: 2, output: 3 },
  };
  const other = { ...row, model: "demo/b", input_tokens: 1_000_000, calls: 2 };
  const usage = {
    swarm_id: "a",
    total: { ...row, calls: 3, input_tokens: row.input_tokens + other.input_tokens },
    members: [
      { name: "author", total: row, models: [row] },
      { name: "reader", total: other, models: [other] },
    ],
  };
  const ui = render(<SwarmBreakdown usage={usage} />);
  expect(ui.getByText("$20002.00")).toBeTruthy();
  expect(ui.queryByText("demo/a")).toBeNull();
  fireEvent.click(ui.getByRole("button", { name: /@author/ }));
  expect(ui.getByText("demo/a")).toBeTruthy();
  fireEvent.click(ui.getByRole("button", { name: "Calls" }));
  const rows = ui.getAllByRole("button", { name: /@(author|reader)/ });
  expect(rows[0].textContent).toContain("@reader");
  expect(rows[1].getAttribute("aria-expanded")).toBe("true");
  expect(ui.queryByText("demo/b")).toBeNull();

  // 成员内缺价和整位成员缺价都只影响小计的完整性。
  const unknown = { ...other, pricing: undefined };
  ui.rerender(
    <SwarmBreakdown
      usage={{
        ...usage,
        total: {
          ...usage.total,
          calls: 5,
          input_tokens: row.input_tokens + 2 * other.input_tokens,
        },
        members: [
          { name: "author", total: usage.total, models: [row, unknown] },
          { name: "reader", total: unknown, models: [unknown] },
        ],
      }}
    />,
  );
  expect(ui.getAllByText("$20000.00*")).toHaveLength(2);
  expect(ui.getByRole("button", { name: /@reader/ }).textContent).toContain("—");
});

it("清理会话后，旧请求的迟到响应不能覆盖重新打开的用量", async () => {
  const pending = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call").mockReturnValueOnce(pending.promise);
  const open = () => render(<UsagePage board={board} />, { wrapper: TooltipProvider });
  open().unmount();
  runSessionCleanups("test");
  const total = { input_tokens: 15, output_tokens: 5 };
  call.mockResolvedValue({ total, models: [] });
  const ui = open();
  await ui.findByText(/20 tokens/);
  await act(async () => pending.resolve({ total: { ...total, output_tokens: 50 }, models: [] }));
  expect(ui.getByText(/20 tokens/)).toBeTruthy();
  expect(call).toHaveBeenCalledTimes(2);
});

it("挂起时可经更多菜单查看用量，点击 Resume swarm 后自动进入管理态预选中中断成员", async () => {
  useI18n.setState({ locale: "zh" });
  const live: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", paused: true },
    members: [
      board.members[0],
      { ...author, session_id: "1", suspended: true, reason: "429" },
      { ...author, session_id: "2", name: "reader", suspended: true },
      { ...author, session_id: "3", name: "tester" },
    ],
  };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: live, read_only: false };
    if (method === "session/usage") {
      const total = { calls: 1, input_tokens: 10, output_tokens: 2, active_ms: 150 };
      const member = { total, name: "author", models: [{ ...total, model: "demo/a:high" }] };
      return { total, models: member.models, swarm: { swarm_id: "a", total, members: [member] } };
    }
    if (method === "swarm/control") return new Promise(() => {});
    throw new Error(method);
  });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect(await view.findByRole("button", { name: "@author · Interrupted" })).toBeTruthy();

  // 主导航仅保留 4 项，Usage 与 Raw 收拢在 More views 菜单
  openDropdown(view.getByRole("button", { name: "More views" }));
  fireEvent.click(await view.findByRole("menuitem", { name: "Usage" }));
  expect((await view.findByRole("region", { name: "Swarm subtotal" })).textContent).toContain(
    "12 tokens",
  );

  fireEvent.click(view.getByRole("button", { name: /Resume swarm/ }));
  fireEvent.click(await view.findByRole("checkbox", { name: "@reader" }));
  expect(call.mock.calls.map(([m]) => m)).toEqual(["swarm/view", "session/usage"]);
  const submit = view.getByRole("button", { name: "Resume 1 interrupted" });
  fireEvent.click(submit);
  fireEvent.click(submit);
  expect(call).toHaveBeenCalledTimes(3);
  expect(call).toHaveBeenLastCalledWith("swarm/control", {
    session_id: "test",
    swarm_id: "a",
    version: 3,
    action: { type: "batch", names: ["author"], model: null, resume: true },
  });
});

it("长板按水位增量读取，点名统计独立于广播与回放方向", async () => {
  const posts: SwarmMessage[] = Array.from({ length: 715 }, (_, i) => ({
    seq: i + 1,
    at_ms: i * 1000,
    author: "author",
    channel: "main",
    text: "@reviewer",
    recipients: ["reviewer"],
    broadcast: i % 2 === 1,
    control: false,
  }));
  const live = { ...summary, head: posts.length };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (_method, args) => {
    const { since, limit } = args as { since: number; limit: number };
    return {
      summary: live,
      messages: posts.slice(since, since + limit),
      more: since + limit < live.head,
    };
  });
  const result = await historyAfter(live, 2, new AbortController().signal);
  expect(call).toHaveBeenCalledTimes(2);
  expect(result.at(0)?.seq).toBe(3);
  expect(result.at(-1)?.seq).toBe(715);
  const index = buildIndex(result, false);
  expect(countAt(index.edges[0].events, 715)).toBe(357);
  expect(countAt(index.edges[0].events, 10)).toBe(4);
  expect(countAt(buildIndex(result, true).edges[0].events, 10)).toBe(8);
  const view = createView({ id: "test" } as SessionInfo);
  applyUpdate(view, { type: "swarm_changed", summary: live });
  applyUpdate(view, { type: "swarm_changed", summary: { ...summary, revision: 1 } });
  expect(view.swarm?.head).toBe(715);
});

it("蜂群模型引用随模型和供应商重命名，保留思考等级", () => {
  const doc = {
    providers: { demo: { models: { a: {} } } },
    swarm: { models: { review: "demo/a:high", execute: "inherit" } },
  };
  expect(findModelRefLabels(doc, "demo", "a")).toEqual(["swarm.models.review"]);
  const renamed = renameModelInDoc(doc, "demo", "a", "b");
  expect(renameProviderInDoc(renamed.doc, "demo", "prod").doc).toMatchObject({
    swarm: { models: { review: "prod/b:high", execute: "inherit" } },
  });
});

it("Overview 呈现 Goal、Running、已完成折叠卡、单列 Threads 与结构化告警并排除辅助角色", async () => {
  useI18n.setState({ locale: "zh" });
  const prevSessions = useTranscript.getState().bySession;
  useTranscript.setState({
    bySession: {
      ...prevSessions,
      test: createView({ id: "test", cwd: "/repo/app" } as SessionInfo),
    },
  });

  const reason = [
    "Subagent prompt failed: HTTP 400 请求参数错误 · 模型推理 · Upstream request failed: [BadRequest] truncated…",
    "请求阶段: 模型推理",
    "上游消息: Upstream request failed: [BadRequest] missing tool message",
    "",
    "Recorded file changes:",
    "/repo/app/src/ui/hud.js +10,-2",
  ].join("\n");

  const parsed = parseMemberReason(reason, "/repo/app");
  expect(parsed.headline).toBe("Subagent prompt failed: HTTP 400 请求参数错误 · 模型推理");
  expect(parsed.details).toHaveLength(2);
  expect(parsed.changes).toEqual([
    { path: "src/ui/hud.js", added: 10, removed: 2, partial: false },
  ]);

  expect(
    groupOverlapWarnings([
      "ui-hud ↔ ui-hud-fix: src/ui/hud.js",
      "ui-hud ↔ ui-hud-fix: src/ui/hud.css",
    ]),
  ).toEqual([
    {
      key: "ui-hud↔ui-hud-fix",
      left: "ui-hud",
      right: "ui-hud-fix",
      paths: ["src/ui/hud.js", "src/ui/hud.css"],
    },
  ]);

  expect(parseEvidence("renderer: [done] @coordinator 渲染完成")).toEqual({
    author: "renderer",
    tag: "done",
    body: "渲染完成",
  });

  const runningBoard: SwarmBoard = {
    ...board,
    goal_summary: "并行修复核心与前端问题并完成验收",
    summary: { ...summary, title: "修复蜂群核心与界面", phase: "running", paused: false, head: 10 },
    warnings: ["ui-hud ↔ ui-hud-fix: src/ui/hud.js", "ui-hud ↔ ui-hud-fix: src/ui/hud.css"],
    members: [
      { ...board.members[0], unread: 2 },
      {
        ...author,
        name: "core",
        task_title: "修复后端路由与停滞范围",
        session_id: "s-core",
        group: "Core scheduling",
        status: "waiting",
        done: true,
        last_post: { seq: 5, text: "已提交核心修复并通过单测" },
      },
      {
        ...author,
        name: "ui-hud",
        task_title: "重构 HUD 布局",
        session_id: "s-hud",
        group: "HUD layout",
        status: "stopped",
        suspended: true,
        reason,
      },
      {
        ...author,
        name: "ui-hud-fix",
        task_title: "验证深浅主题与交互",
        session_id: "s-fix",
        group: "HUD layout",
        status: "working",
        activity: "运行 vitest 回归测试",
      },
      { ...author, name: "monitor", kind: "monitor", session_id: "s-mon", status: "waiting" },
    ],
  };

  vi.spyOn(rpc, "call").mockResolvedValue({ board: runningBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  // 运行中仅单成员中断：展示 Recover · 1 而非 Resume swarm
  expect(await view.findByRole("button", { name: "Recover · 1" })).toBeTruthy();
  expect(view.queryByRole("button", { name: /Resume swarm/ })).toBeNull();

  // Goal 副标题与 Running 卡片直接列出活跃与中断任务
  expect(view.getByText("并行修复核心与前端问题并完成验收")).toBeTruthy();
  const runningSection = view.getByRole("region", { name: "Running" });
  expect(within(runningSection).getByText("验证深浅主题与交互")).toBeTruthy();
  expect(within(runningSection).getByText("运行 vitest 回归测试")).toBeTruthy();

  // 已完成进度卡统计 1 of 3 并展示最近发帖摘要；Threads 单列展示分组
  expect(view.getByText("1 of 3")).toBeTruthy();
  expect(view.getByText("已提交核心修复并通过单测")).toBeTruthy();
  const threadsSection = view.getByRole("region", { name: "Threads" });
  expect(within(threadsSection).getByText("Core scheduling")).toBeTruthy();
  expect(within(threadsSection).getByText("HUD layout")).toBeTruthy();

  // 底部团队筛选排除 monitor
  const teamSection = view.getByRole("region", { name: "The team" });
  expect(within(teamSection).getByRole("button", { name: "@core · Done" })).toBeTruthy();
  expect(within(teamSection).queryByRole("button", { name: /@monitor/ })).toBeNull();

  // Attention 可展开查看结构化诊断与相对路径变更，不因协调者未读游标渲染告警条
  const attention = view.getByRole("region", { name: "Attention" });
  expect(within(attention).queryByText(/Unread/)).toBeNull();
  fireEvent.click(within(attention).getByRole("button", { name: "Details" }));
  expect(within(attention).getByText("src/ui/hud.js")).toBeTruthy();

  useTranscript.setState({ bySession: prevSessions });
});

it("Members 默认无多选框保持极简名册，点击 Manage 开启批量暂停与移除", async () => {
  useI18n.setState({ locale: "zh" });
  const runningBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", paused: false },
    members: [
      board.members[0],
      { ...author, name: "author", session_id: "s-1", status: "working" },
      { ...author, name: "reader", session_id: "s-2", status: "waiting" },
    ],
  };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: runningBoard, read_only: false };
    if (method === "swarm/control") return { board: runningBoard, read_only: false };
    throw new Error(method);
  });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  await view.findByRole("button", { name: /Overview/ });

  fireEvent.click(view.getByRole("button", { name: /^Members/ }));
  // 默认名册视图不展示多选框与批量条
  expect(view.queryByRole("checkbox")).toBeNull();

  fireEvent.click(await view.findByRole("button", { name: "Manage" }));
  fireEvent.click(await view.findByRole("button", { name: "All members" }));
  fireEvent.click(view.getByRole("button", { name: "Pause · 2" }));
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("swarm/control", {
      session_id: "test",
      swarm_id: "a",
      version: 3,
      action: { type: "batch_pause", names: ["author", "reader"] },
    }),
  );

  fireEvent.click(await view.findByRole("button", { name: "Manage" }));
  fireEvent.click(await view.findByRole("button", { name: "All members" }));
  fireEvent.click(view.getByRole("button", { name: "Remove · 2" }));
  fireEvent.click(view.getByRole("button", { name: "Confirm" }));
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("swarm/control", {
      session_id: "test",
      swarm_id: "a",
      version: 3,
      action: { type: "batch_kill", names: ["author", "reader"] },
    }),
  );
});

it("Board 采用正序聊天流、顶部加载旧帖，点击折叠简报帖展示写入范围与验收条件", async () => {
  useI18n.setState({ locale: "zh" });
  const rawBriefPost = [
    "@renderer [render] 工作区 /repo/app。",
    "【角色】只写渲染模块，先读 `atlas.js` 再改代码。",
    "【renderer.js】实现 Three 与 Canvas2D 双后端。",
    "- 保持纯 ESM 零构建。",
    'Write scope (not a lock): ["src/render/camera.js", "src/render/renderer.js"]',
    "Dependencies: atlas.js",
    "Acceptance: node --check 通过",
  ].join("\n");

  expect(parseBriefPost(rawBriefPost)).toEqual({
    group: "render",
    brief: [
      "工作区 /repo/app。",
      "【角色】只写渲染模块，先读 `atlas.js` 再改代码。",
      "【renderer.js】实现 Three 与 Canvas2D 双后端。",
      "- 保持纯 ESM 零构建。",
    ].join("\n"),
    writes: ["src/render/camera.js", "src/render/renderer.js"],
    dependencies: "atlas.js",
    acceptance: "node --check 通过",
  });

  // 兼容新版精简简报格式，且不误判带 [done] 证据标签的普通交付帖
  expect(
    parseBriefPost(
      "@renderer Own src/render/camera.js and src/render/renderer.js.\nWrite scope: src/render/camera.js, src/render/renderer.js",
    ),
  ).toEqual({
    group: null,
    brief: "Own src/render/camera.js and src/render/renderer.js.",
    writes: ["src/render/camera.js", "src/render/renderer.js"],
    dependencies: "",
    acceptance: "",
  });
  expect(
    parseBriefPost("@coordinator [done] All green.\nDependencies: updated lockfile"),
  ).toBeNull();

  const liveSummary: SwarmSummary = { ...summary, phase: "running", head: 4 };
  const liveBoard: SwarmBoard = {
    ...board,
    summary: liveSummary,
    members: [
      { ...board.members[0], processed: 2 },
      { ...author, name: "renderer", session_id: "s-1", status: "working" },
      { ...author, name: "verifier", session_id: "s-2", status: "working" },
    ],
  };
  const allPosts: SwarmMessage[] = [
    {
      seq: 1,
      at_ms: 1_000,
      author: "coordinator",
      channel: "main",
      text: rawBriefPost,
      recipients: ["renderer"],
      broadcast: false,
      control: false,
    },
    {
      seq: 2,
      at_ms: 2_000,
      author: "coordinator",
      channel: "main",
      text: "@verifier 审查渲染改动",
      recipients: ["verifier"],
      broadcast: false,
      control: false,
    },
    {
      seq: 3,
      at_ms: 3_000,
      author: "renderer",
      channel: "main",
      text: "@verifier 已完成初步渲染",
      recipients: ["verifier"],
      broadcast: false,
      control: false,
    },
    {
      seq: 4,
      at_ms: 4_000,
      author: "verifier",
      channel: "main",
      text: "@coordinator 验证通过",
      recipients: ["coordinator"],
      broadcast: false,
      control: false,
    },
  ];

  vi.spyOn(rpc, "call").mockImplementation(async (method, rawArgs) => {
    if (method === "swarm/view") return { board: liveBoard, read_only: false };
    if (method === "swarm/messages") {
      const args = (rawArgs ?? {}) as { before?: number; since?: number };
      if (args.before === 3) {
        return { summary: liveSummary, messages: allPosts.slice(0, 2), more: false };
      }
      return { summary: liveSummary, messages: allPosts.slice(2), more: true };
    }
    throw new Error(method);
  });

  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  fireEvent.click(await view.findByRole("button", { name: /^Board/ }));
  expect(await view.findByText("验证通过")).toBeTruthy();

  const seqs = () =>
    Array.from(view.container.querySelectorAll("[data-seq]")).map((el) =>
      Number(el.getAttribute("data-seq")),
    );
  // 正序展示最新窗口 [3, 4] 且带 New 未读分隔线
  expect(seqs()).toEqual([3, 4]);
  expect(view.getByText("New")).toBeTruthy();
  for (const row of view.getAllByRole("article")) {
    expect(row.className).not.toMatch(/(?:^|\s)bg-/);
    expect(row.classList.contains("hover:bg-surface-hover")).toBe(true);
    expect(within(row).queryByRole("button", { name: "Show more" })).toBeNull();
  }

  // 顶部续页加载旧帖：拼在上方保持正序 [1, 2, 3, 4]
  fireEvent.click(view.getByRole("button", { name: "Load earlier posts" }));
  expect(await view.findByText("审查渲染改动")).toBeTruthy();
  expect(seqs()).toEqual([1, 2, 3, 4]);

  // 简报帖默认干净渲染正文，不裸露 Write scope 调试数组；展开后显示路径与验收条件
  expect(view.container.textContent).not.toContain("Write scope (not a lock):");
  const post1 = view.container.querySelector('[data-seq="1"]') as HTMLElement;
  fireEvent.click(within(post1).getByRole("button", { name: "Show more" }));
  expect(within(post1).getByText("src/render/camera.js")).toBeTruthy();
  expect(within(post1).getByText("node --check 通过")).toBeTruthy();
});

it("Board 长帖只预览两行纯文本，展开后可查看完整校验值和跳转引用", async () => {
  const digest = "5502f948".repeat(8);
  const post: SwarmMessage = {
    seq: 2,
    at_ms: 2_000,
    author: "verifier",
    channel: "main",
    text: `@coordinator **交付核对通过**，见 #1。\nsha256 \`${digest}\`\n${"交付记录。".repeat(50)}`,
    recipients: ["coordinator"],
    broadcast: false,
    control: false,
  };
  const live = { ...summary, head: 2 };
  vi.spyOn(rpc, "call").mockResolvedValue({ summary: live, messages: [post], more: false });
  const jump = vi.fn();
  const view = render(
    <TooltipProvider>
      <Messages board={{ ...board, summary: live }} target={2} jump={jump} />
    </TooltipProvider>,
  );
  const row = await view.findByRole("article");
  expect(row.className).not.toMatch(/(?:^|\s)bg-/);
  expect(row.querySelector('[aria-current="location"]')?.textContent).toBe("#2");
  const preview = within(row).getByText(/^交付核对通过，见 #1。/);
  expect(preview.classList.contains("line-clamp-2")).toBe(true);
  expect(row.textContent).not.toContain(digest);
  expect(row.querySelector("strong, code")).toBeNull();

  const toggle = within(row).getByRole("button", { name: "Show more" });
  expect(toggle.classList.contains("sr-only")).toBe(false);
  fireEvent.click(toggle);
  expect(row.querySelector("strong")?.textContent).toBe("交付核对通过");
  expect(row.querySelector("code")?.textContent).toBe(digest);
  fireEvent.click(within(row).getByRole("button", { name: "#1" }));
  expect(jump).toHaveBeenCalledWith(1);
  fireEvent.click(within(row).getByRole("button", { name: "Show less" }));
  expect(row.textContent).not.toContain(digest);
});

it("Board 首次排版后内容增高仍跟随最新帖，手动上翻后暂停跟随", async () => {
  const posts: SwarmMessage[] = [1, 2, 3].map((seq) => ({
    seq,
    at_ms: seq * 1_000,
    author: "author",
    channel: "main",
    text: `帖子 ${seq}`,
    recipients: [],
    broadcast: false,
    control: false,
  }));
  const call = vi.spyOn(rpc, "call");
  const feed = (head: number) => {
    const live: SwarmSummary = { ...summary, phase: "running", head };
    call.mockResolvedValue({ summary: live, messages: posts.slice(0, head), more: false });
    return (
      <TooltipProvider>
        <Messages board={{ ...board, summary: live }} jump={vi.fn()} />
      </TooltipProvider>
    );
  };
  const view = render(feed(1));
  await view.findByText("帖子 1");
  const list = view.container.querySelector(".overflow-y-auto") as HTMLElement;

  // 首帧后才测得实际高度，滚动事件到达时用户没有移动滚动条。
  Object.defineProperties(list, { scrollHeight: { value: 1200 }, clientHeight: { value: 400 } });
  fireEvent.scroll(list);
  expect(view.queryByRole("button", { name: "Latest" })).toBeNull();
  view.rerender(feed(2));
  await view.findByText("帖子 2");
  expect(list.classList.contains("flex-col-reverse")).toBe(true);
  expect(list.scrollTop).toBe(0);

  fireEvent.scroll(list, { target: { scrollTop: -160 } });
  view.rerender(feed(3));
  expect(view.queryByText("帖子 3")).toBeNull();
  expect(list.scrollTop).toBe(-160);
  fireEvent.click(view.getByRole("button", { name: "New messages" }));
  await view.findByText("帖子 3");
  expect(list.scrollTop).toBe(0);
});

it("Members 行尾菜单支持单成员 Pause/Resume 与详情弹窗（换模与完整简报）", async () => {
  useI18n.setState({ locale: "zh" });
  const longBrief = [
    "工作区 /repo/app (共享文件系统)。",
    "【角色】renderer: 只写 `src/render/camera.js` 与 `src/render/renderer.js`。",
    "- 维持 60fps 并通过静态校验。",
  ].join("\n");

  expect(plainPreview(longBrief, 40)).not.toContain("\n");
  expect(memberTaskTitle({ name: "renderer", brief: longBrief })).toBe(
    "只写 src/render/camera.js 与 src/render/renderer.js",
  );
  // 括号内分号不再误切出残缺括号，中文句号无空格也能干净断句。
  expect(
    memberTaskTitle({
      name: "verifier-sim",
      brief:
        "verifier-sim（只读实现文件；仅写 tests/headless.mjs）。独立复验 parity 阶段 6 核心逻辑并更新报告。",
    }),
  ).toBe("独立复验 parity 阶段 6 核心逻辑并更新报告");
  expect(
    memberTaskTitle({
      name: "verifier-front",
      brief: "verifier-front（只读实现文件；仅写 tests/front-check.mjs）",
    }),
  ).toBe("只读实现文件");
  expect(
    memberTaskTitle({
      name: "sim-core",
      brief: "只写 src/game/world.js。先读 src/game 下 constants/rng/ecs/...",
    }),
  ).toBe("只写 src/game/world.js");

  const runningBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", paused: false },
    members: [
      board.members[0],
      {
        ...author,
        name: "renderer",
        group: "render",
        session_id: "s-render",
        status: "working",
        brief: longBrief,
        writes: ["src/render/camera.js", "src/render/renderer.js"],
        last_post: {
          seq: 9,
          text: "@coordinator [done] 已集成 `realTex.js` 与 **Three** 双后端",
        },
      },
    ],
  };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: runningBoard, read_only: false };
    if (method === "swarm/control") return { board: runningBoard, read_only: false };
    throw new Error(method);
  });

  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  fireEvent.click(await view.findByRole("button", { name: /^Members/ }));
  // 名册行默认不重复展示 writes 路径胶囊，并净化 last_post 中的 Markdown 反引号/加粗符号。
  expect(view.queryByText(/camera\.js \+1/)).toBeNull();
  expect(view.getByText("已集成 realTex.js 与 Three 双后端")).toBeTruthy();
  openDropdown(await view.findByRole("button", { name: "Member actions · @renderer" }));
  fireEvent.click(await view.findByRole("menuitem", { name: "Pause" }));
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("swarm/control", {
      session_id: "test",
      swarm_id: "a",
      version: 3,
      action: { type: "batch_pause", names: ["renderer"] },
    }),
  );

  // 打开详情弹窗可核查写入范围、格式化简报并切换模型
  openDropdown(view.getByRole("button", { name: "Member actions · @renderer" }));
  fireEvent.click(await view.findByRole("menuitem", { name: "Details & brief" }));
  expect(await view.findByRole("button", { name: "Model · renderer" })).toBeTruthy();
  expect(view.getAllByText("src/render/camera.js").length).toBeGreaterThan(0);
  expect(view.getByText("【角色】")).toBeTruthy();

  cleanup();
  call.mockClear();

  const pausedBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", paused: true },
    members: [
      { ...board.members[0], suspended: true, status: "stopped" },
      { ...author, name: "author", session_id: "s-1", suspended: true, status: "stopped" },
    ],
  };
  call.mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: pausedBoard, read_only: false };
    if (method === "swarm/control") return { board: pausedBoard, read_only: false };
    throw new Error(method);
  });

  const pausedView = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  fireEvent.click(await pausedView.findByRole("button", { name: /^Members/ }));
  openDropdown(await pausedView.findByRole("button", { name: "Member actions · @author" }));
  expect(pausedView.queryByRole("menuitem", { name: "Pause" })).toBeNull();
  fireEvent.click(await pausedView.findByRole("menuitem", { name: "Resume" }));
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("swarm/control", {
      session_id: "test",
      swarm_id: "a",
      version: 3,
      action: { type: "batch", names: ["author"], model: null, resume: true },
    }),
  );

  openDropdown(pausedView.getByRole("button", { name: "Member actions · @coordinator" }));
  fireEvent.click(await pausedView.findByRole("menuitem", { name: "Resume" }));
  await waitFor(() =>
    expect(call).toHaveBeenCalledWith("swarm/control", {
      session_id: "test",
      swarm_id: "a",
      version: 3,
      action: { type: "batch", names: ["coordinator"], model: null, resume: true },
    }),
  );
});

it("planning 转 pending 时自动切到 Members，期间允许手动切回 Overview", async () => {
  useI18n.setState({ locale: "zh" });
  const prevSessions = useTranscript.getState().bySession;
  const planningBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "planning", revision: 1, version: 1 },
  };
  const pendingBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "pending", revision: 2, version: 2 },
  };
  let current = planningBoard;
  vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: current, read_only: false };
    throw new Error(method);
  });

  try {
    useTranscript.setState({
      bySession: {
        ...prevSessions,
        test: createView({ id: "test" } as SessionInfo),
      },
    });
    const view = render(
      <TooltipProvider>
        <SwarmPanel sessionId="test" />
      </TooltipProvider>,
    );
    expect(
      (await view.findByRole("button", { name: /^Overview/ })).getAttribute("aria-pressed"),
    ).toBe("true");

    current = pendingBoard;
    act(() => {
      useTranscript.getState().mutate("test", (s) => {
        s.swarm = pendingBoard.summary;
      });
    });
    expect(await view.findByRole("button", { name: "Approve" })).toBeTruthy();
    expect(view.getByRole("button", { name: /^Members/ }).getAttribute("aria-pressed")).toBe(
      "true",
    );

    fireEvent.click(view.getByRole("button", { name: /^Overview/ }));
    expect(view.getByRole("button", { name: /^Overview/ }).getAttribute("aria-pressed")).toBe(
      "true",
    );

    const pendingRev3: SwarmBoard = {
      ...pendingBoard,
      summary: { ...pendingBoard.summary, revision: 3, version: 3 },
    };
    current = pendingRev3;
    act(() => {
      useTranscript.getState().mutate("test", (s) => {
        s.swarm = pendingRev3.summary;
      });
    });
    await waitFor(() =>
      expect(view.getByRole("button", { name: /^Overview/ }).getAttribute("aria-pressed")).toBe(
        "true",
      ),
    );
  } finally {
    useTranscript.setState({ bySession: prevSessions });
  }
});

it("整群 paused 时 Overview 告警区保留 Recover，但隐藏 Accept/Reject/Remove", async () => {
  useI18n.setState({ locale: "zh" });
  const pausedBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", paused: true },
    members: [
      board.members[0],
      {
        ...author,
        name: "author",
        session_id: "s-1",
        status: "stopped",
        suspended: true,
        reason: "429",
        proposed_model: "demo/b",
      },
    ],
  };
  vi.spyOn(rpc, "call").mockResolvedValue({ board: pausedBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  const attention = await view.findByRole("region", { name: "Attention" });
  expect(within(attention).queryByRole("button", { name: "Accept" })).toBeNull();
  expect(within(attention).queryByRole("button", { name: "Reject" })).toBeNull();
  expect(within(attention).queryByRole("button", { name: "Remove" })).toBeNull();

  fireEvent.click(within(attention).getByRole("button", { name: "Recover" }));
  expect((await view.findByRole("checkbox", { name: "@author" })).getAttribute("data-state")).toBe(
    "checked",
  );
});

it("Board 搜索敲字不重建列表、防抖期不闪空态且丢弃过期响应", async () => {
  useI18n.setState({ locale: "zh" });
  const liveSummary: SwarmSummary = { ...summary, phase: "running", head: 2 };
  const liveBoard: SwarmBoard = { ...board, summary: liveSummary };
  const deferred = new Map<string, { resolve: (posts: SwarmMessage[]) => void }>();
  const makePost = (seq: number, text: string): SwarmMessage => ({
    seq,
    at_ms: seq * 1_000,
    author: "author",
    channel: "main",
    text,
    recipients: [],
    broadcast: false,
    control: false,
  });

  vi.spyOn(rpc, "call").mockImplementation(async (method, rawArgs) => {
    if (method === "swarm/view") return { board: liveBoard, read_only: false };
    if (method === "swarm/messages") {
      const search = ((rawArgs ?? {}) as { search?: string }).search ?? "";
      if (!search) return { summary: liveSummary, messages: [], more: false };
      return new Promise((resolve) => {
        deferred.set(search, {
          resolve: (messages) => resolve({ summary: liveSummary, messages, more: false }),
        });
      });
    }
    throw new Error(method);
  });

  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  fireEvent.click(await view.findByRole("button", { name: /^Board/ }));
  expect(await view.findByText("没有匹配的帖子")).toBeTruthy();

  vi.useFakeTimers();
  try {
    const searchInput = view.getByRole("searchbox", { name: "搜索正文" });
    const scrollContainer = view.container.querySelector(".overflow-y-auto");
    expect(scrollContainer).toBeTruthy();

    fireEvent.change(searchInput, { target: { value: "a" } });
    expect(view.queryByText("没有匹配的帖子")).toBeNull();
    expect(view.container.querySelector(".overflow-y-auto")).toBe(scrollContainer);

    await act(async () => {
      vi.advanceTimersByTime(180);
    });
    expect(deferred.has("a")).toBe(true);

    fireEvent.change(searchInput, { target: { value: "ab" } });
    await act(async () => {
      vi.advanceTimersByTime(180);
    });
    expect(deferred.has("ab")).toBe(true);
    expect(view.container.querySelector(".overflow-y-auto")).toBe(scrollContainer);

    await act(async () => {
      deferred.get("ab")?.resolve([makePost(2, "fresh-ab")]);
    });
    expect(view.getByText("fresh-ab")).toBeTruthy();

    await act(async () => {
      deferred.get("a")?.resolve([makePost(1, "stale-a")]);
    });
    expect(view.getByText("fresh-ab")).toBeTruthy();
    expect(view.queryByText("stale-a")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

it("useHistory 与 Timeline 在切换 swarm_id 或 root_id 时重置缓存防止串群", async () => {
  useI18n.setState({ locale: "zh" });
  const prevSessions = useTranscript.getState().bySession;
  const makePost = (seq: number, text: string): SwarmMessage => ({
    seq,
    at_ms: seq * 1_000,
    author: "author",
    channel: "main",
    text,
    recipients: [],
    broadcast: false,
    control: false,
  });
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method, rawArgs) => {
    const args = (rawArgs ?? {}) as {
      session_id: string;
      swarm_id: string;
      since?: number;
      screenshots?: boolean;
    };
    if (method === "swarm/view") {
      const nextSwarm = useTranscript.getState().bySession.test?.swarm;
      return {
        board: {
          ...board,
          summary: nextSwarm ?? {
            ...summary,
            root_id: "r1",
            swarm_id: "s1",
            phase: "running",
            head: 2,
          },
        },
        read_only: false,
      };
    }
    if (method === "swarm/messages") {
      if (args.screenshots) {
        const tag = `${args.session_id}:${args.swarm_id}`;
        return {
          summary: {
            ...summary,
            root_id: args.session_id,
            swarm_id: args.swarm_id,
            head: args.swarm_id === "s1" ? 2 : 3,
          },
          messages: [
            {
              ...makePost(1, `shot-${tag}`),
              screenshot: "s.png",
            },
          ],
          more: false,
        };
      }
      const head = args.session_id === "r2" ? 3 : 2;
      const messages = Array.from({ length: head }, (_, i) =>
        makePost(i + 1, `${args.session_id}:${args.swarm_id}#${i + 1}`),
      ).filter((m) => m.seq > (args.since ?? 0));
      return {
        summary: { ...summary, root_id: args.session_id, swarm_id: args.swarm_id, head },
        messages,
        more: false,
      };
    }
    throw new Error(method);
  });

  const { result, rerender } = renderHook(({ s }) => useHistory(s), {
    initialProps: { s: { ...summary, root_id: "r1", swarm_id: "s1", head: 2 } },
  });
  await waitFor(() =>
    expect(result.current.posts.map((p) => p.text)).toEqual(["r1:s1#1", "r1:s1#2"]),
  );

  rerender({ s: { ...summary, root_id: "r1", swarm_id: "s2", head: 2 } });
  expect(result.current.posts).toEqual([]);
  await waitFor(() =>
    expect(result.current.posts.map((p) => p.text)).toEqual(["r1:s2#1", "r1:s2#2"]),
  );

  rerender({ s: { ...summary, root_id: "r2", swarm_id: "s2", head: 3 } });
  expect(result.current.posts).toEqual([]);
  await waitFor(() =>
    expect(result.current.posts.map((p) => p.text)).toEqual(["r2:s2#1", "r2:s2#2", "r2:s2#3"]),
  );

  try {
    call.mockClear();
    const s1Summary: SwarmSummary = {
      ...summary,
      root_id: "r1",
      swarm_id: "s1",
      phase: "running",
      head: 2,
      revision: 1,
    };
    const s2Summary: SwarmSummary = {
      ...summary,
      root_id: "r1",
      swarm_id: "s2",
      phase: "running",
      head: 3,
      revision: 2,
    };
    useTranscript.setState({
      bySession: {
        ...prevSessions,
        test: { ...createView({ id: "test" } as SessionInfo), swarm: s1Summary },
      },
    });
    const view = render(
      <TooltipProvider>
        <SwarmPanel sessionId="test" />
      </TooltipProvider>,
    );
    expect(await view.findByText(/shot-r1:s1/)).toBeTruthy();

    act(() => {
      useTranscript.getState().mutate("test", (s) => {
        s.swarm = s2Summary;
      });
    });
    expect(await view.findByText(/shot-r1:s2/)).toBeTruthy();
    expect(view.queryByText(/shot-r1:s1/)).toBeNull();
    const s2ShotCalls = call.mock.calls.filter(
      ([m, args]) =>
        m === "swarm/messages" &&
        (args as { swarm_id?: string; screenshots?: boolean }).swarm_id === "s2" &&
        (args as { screenshots?: boolean }).screenshots,
    );
    expect((s2ShotCalls[0]?.[1] as { since?: number } | undefined)?.since).toBeUndefined();
  } finally {
    useTranscript.setState({ bySession: prevSessions });
  }
});

it("Screenshots 胶片带按最新靠左净化文案，并支持画廊灯箱翻图与跳帖", async () => {
  useI18n.setState({ locale: "zh" });
  expect(
    cleanPostSnippet("[done] @coordinator @renderer @ui-shell 引用 #17 — 主界面渲染正常"),
  ).toBe("引用 #17 — 主界面渲染正常");
  expect(cleanPostSnippet("@coordinator @verifier 校验研究面板正常")).toBe("校验研究面板正常");

  const shotSummary: SwarmSummary = {
    ...summary,
    root_id: "r1",
    swarm_id: "s1",
    phase: "running",
    head: 12,
  };
  const shotBoard: SwarmBoard = {
    ...board,
    summary: shotSummary,
    members: [
      board.members[0],
      { ...author, name: "verifier", session_id: "v1", status: "working" },
    ],
  };
  const shotPosts: SwarmMessage[] = [
    {
      seq: 5,
      at_ms: 1_000,
      author: "verifier",
      channel: "main",
      text: "[done] @coordinator @renderer 旧版截图",
      recipients: ["coordinator", "renderer"],
      broadcast: false,
      control: false,
      screenshot: "artifact://artifacts/old.png",
    },
    {
      seq: 12,
      at_ms: 2_000,
      author: "verifier",
      channel: "main",
      text: "[done] @coordinator @ui-shell 最新验证画面",
      recipients: ["coordinator", "ui-shell"],
      broadcast: false,
      control: false,
      screenshot: "artifact://artifacts/new.png",
    },
  ];

  vi.spyOn(rpc, "call").mockImplementation(async (method, rawArgs) => {
    if (method === "swarm/view") return { board: shotBoard, read_only: false };
    if (method === "swarm/messages") {
      const args = (rawArgs ?? {}) as { screenshots?: boolean };
      return {
        summary: shotSummary,
        messages: args.screenshots ? shotPosts : shotPosts,
        more: false,
      };
    }
    throw new Error(method);
  });

  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  const section = await view.findByRole("region", { name: "Screenshots" });
  const tiles = within(section).getAllByRole("button", { name: /^Preview #/ });
  // 最新截图 #12 排在最左，#5 在右；文案剥离了开头 [done] 与 @mentions。
  expect(tiles.map((el) => el.getAttribute("aria-label"))).toEqual([
    "Preview #12 @verifier",
    "Preview #5 @verifier",
  ]);
  expect(within(section).getByText("最新验证画面")).toBeTruthy();
  expect(within(section).getByText("旧版截图")).toBeTruthy();
  expect(within(section).queryByText(/@coordinator/)).toBeNull();

  // 点击最新缩略图进入画廊灯箱，走 /swarm/screenshot 路由并支持下一张切到 #5。
  fireEvent.click(tiles[0]);
  const dialog = await view.findByRole("dialog");
  const img = dialog.querySelector("img");
  expect(img?.getAttribute("src")).toContain("/swarm/screenshot");
  expect(img?.getAttribute("src")).toContain("seq=12");
  expect(within(dialog).getByText("1/2")).toBeTruthy();

  fireEvent.click(within(dialog).getByRole("button", { name: "Next" }));
  expect(dialog.querySelector("img")?.getAttribute("src")).toContain("seq=5");
  expect(within(dialog).getByText("2/2")).toBeTruthy();

  // 点击 Go to #5 关闭灯箱并跳到 Board 页签。
  fireEvent.click(within(dialog).getByRole("button", { name: "Go to #5" }));
  await waitFor(() =>
    expect(view.getByRole("button", { name: /^Board/ }).getAttribute("aria-pressed")).toBe("true"),
  );
});

it("Threads 优先使用 group_summaries、组内状态置顶折叠已完成项，并将超 2 条已完成线程归档", async () => {
  useI18n.setState({ locale: "zh" });
  const makeMember = (
    name: string,
    group: string,
    overrides: Partial<SwarmMember> = {},
  ): SwarmMember => ({
    ...author,
    name,
    group,
    task_title: `Task ${name}`,
    session_id: `s-${name}`,
    status: "waiting",
    done: false,
    ...overrides,
  });

  const members: SwarmMember[] = [
    board.members[0],
    // 首个 moving 线程（parity）：3 个 done + 1 个 working，验证排序与组内折叠
    makeMember("p-done-1", "parity", { done: true }),
    makeMember("p-done-2", "parity", { done: true }),
    makeMember("p-done-3", "parity", { done: true }),
    makeMember("p-run", "parity", { status: "working", activity: "Running parity checks" }),
    // 第二个 moving 线程（audio）：默认折叠
    makeMember("a-run", "audio", { status: "working", activity: "Mixing audio" }),
    // 3 个 done 线程：超过 2 条应归入底部 Completed 分组
    makeMember("d1", "phase-1", { done: true }),
    makeMember("d2", "phase-2", { done: true }),
    makeMember("d3", "phase-3", { done: true }),
  ];

  // 校验 buildThreads 组内排序（working 在 done 前）与 group_summaries 透传
  const built = buildThreads(members.slice(1), "Group", {
    parity: "Ship embark finder, chunk SoA and 3D map UI",
    "phase-1": "Bootstrap core state",
  });
  const parityGroup = built.find((g) => g.name === "parity");
  expect(parityGroup?.summary).toBe("Ship embark finder, chunk SoA and 3D map UI");
  expect(parityGroup?.list[0]?.name).toBe("p-run");

  const bigBoard: SwarmBoard = {
    ...board,
    summary: { ...summary, phase: "running", head: 0 },
    group_summaries: {
      parity: "Ship embark finder, chunk SoA and 3D map UI",
      "phase-1": "Bootstrap core state",
    },
    members,
  };

  vi.spyOn(rpc, "call").mockResolvedValue({ board: bigBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  const threadsSection = await view.findByRole("region", { name: "Threads" });
  // parity 使用协议 group_summaries 且作为首个活跃线程默认展开；audio 默认折叠。
  expect(
    within(threadsSection).getByText("Ship embark finder, chunk SoA and 3D map UI"),
  ).toBeTruthy();
  const parityBtn = within(threadsSection).getByRole("button", { name: /parity/ });
  const audioBtn = within(threadsSection).getByRole("button", { name: /audio/ });
  expect(parityBtn.getAttribute("aria-expanded")).toBe("true");
  expect(audioBtn.getAttribute("aria-expanded")).toBe("false");

  // parity 展开态优先展示运行中的 p-run，并把 3 条已完成折叠进 Show 3 completed。
  expect(within(threadsSection).getByText("Task p-run")).toBeTruthy();
  const showCompleted = within(threadsSection).getByRole("button", { name: "Show 3 completed" });
  expect(showCompleted.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(showCompleted);
  expect(within(threadsSection).getByRole("button", { name: "Hide completed" })).toBeTruthy();
  expect(within(threadsSection).getByText("Task p-done-1")).toBeTruthy();

  // 3 条已完成线程归入默认收起的 Completed 3 分组，且展开分组后单卡折叠态隐藏摘要。
  const completedToggle = within(threadsSection).getByRole("button", { name: /Completed\s*3/ });
  expect(completedToggle.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(completedToggle);
  expect(completedToggle.getAttribute("aria-expanded")).toBe("true");
  const phase1Btn = within(threadsSection).getByRole("button", { name: /phase-1/ });
  expect(phase1Btn.getAttribute("aria-expanded")).toBe("false");
  expect(within(threadsSection).queryByText("Bootstrap core state")).toBeNull();
  // 点开 phase-1 后展示其 group_summary 与子任务。
  fireEvent.click(phase1Btn);
  expect(within(threadsSection).getByText("Bootstrap core state")).toBeTruthy();
  expect(within(threadsSection).getByText("Task d1")).toBeTruthy();
});

it("无 suspended 的 stopped 工蜂在总览与状态点中不再伪装成 Not started / Live / Done", async () => {
  useI18n.setState({ locale: "zh" });
  const stoppedBoard: SwarmBoard = {
    ...board,
    summary: {
      ...summary,
      phase: "running",
      paused: false,
      pulse: { members: 3, working: 0, queued: 0, interrupted: 0 },
    },
    members: [
      { ...board.members[0], status: "waiting" },
      {
        ...author,
        name: "deploy",
        session_id: "s-deploy",
        group: "本机部署",
        task_title: "提交快照并替换本机服务",
        status: "stopped",
        suspended: false,
        done: false,
        reason: null,
        last_post: { seq: 127, text: "已发现上层卸载问题" },
      },
      {
        ...author,
        name: "frontend",
        session_id: "s-fe",
        group: "前端",
        status: "waiting",
        done: true,
      },
    ],
  };
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ board: stoppedBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  // 右上状态指示器显示 Stopped，不冒充 Live 或 Waiting。
  expect((await view.findByRole("status")).textContent).toBe("Stopped");
  // Attention 区块显式列出无 reason 的 stopped 未完工成员。
  const attention = view.getByRole("region", { name: "Attention" });
  expect(within(attention).getByText("@deploy")).toBeTruthy();
  // Thread 卡片显示 Stopped，绝不误显为 Not started。
  const threads = view.getByRole("region", { name: "Threads" });
  expect(within(threads).getByText("Stopped")).toBeTruthy();
  expect(within(threads).queryByText("Not started")).toBeNull();
  // 蜜蜂姿态不再是休眠 parked（无 zZ），而是 error 告警。
  const deployBee = view.getByRole("button", { name: "@deploy · Stopped" }).querySelector("svg");
  expect(deployBee?.getAttribute("data-pose")).toBe("error");

  // 若 phase 已切至 Complete 且仍有未完工 stopped 成员，状态点保留告警后缀而不纯绿显示 Done。
  cleanup();
  call.mockResolvedValue({
    board: { ...stoppedBoard, summary: { ...stoppedBoard.summary, phase: "complete" } },
    read_only: false,
  });
  const doneView = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect((await doneView.findByRole("status")).textContent).toBe("Done · Stopped");
});

it("swarm_activity_changed 原地更新活动短语且不触发 swarm/view，失焦期间推迟背景重拉至恢复聚焦", async () => {
  useI18n.setState({ locale: "zh" });
  resetSubscriptionsForTest();
  const baseSummary: SwarmSummary = {
    ...summary,
    phase: "running",
    paused: false,
    revision: 20,
    pulse: { members: 2, working: 1, queued: 0, interrupted: 0 },
  };
  const liveBoard: SwarmBoard = {
    ...board,
    summary: baseSummary,
    members: [
      { ...board.members[0], status: "waiting" },
      { ...author, status: "working", activity: "Read old.rs" },
    ],
  };

  useTranscript.getState().ensureView({
    id: "test",
    title: "test",
    model: "m",
    permission: "full",
    engine: "standard",
    autonomy: "default",
    plan_active: false,
    fast_mode: false,
    engine_locked: false,
    cwd: "/tmp",
    created_at_ms: 0,
    updated_at_ms: 0,
  });
  useTranscript.getState().mutate("test", (v) => {
    v.swarm = baseSummary;
  });
  beginAttach("test", "observe");
  commitAttach(
    "test",
    {
      subscription_id: "sub-1",
      epoch: 1,
      seq: 1,
      read_only: true,
      snapshot: { kind: "inline", snapshot: {} as never },
    } as never,
    "observe",
    () => {},
  );

  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: liveBoard, read_only: false };
    throw new Error(method);
  });

  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect((await view.findAllByText("Read old.rs")).length).toBeGreaterThan(0);
  expect(call.mock.calls.filter(([m]) => m === "swarm/view")).toHaveLength(1);
  // Running 卡片里的 xs 尺寸 BeeChip 保留 working 姿态但使用静态单 SVG，不提升双振翅 GPU 合成层。
  const runningSection = view.getByRole("region", { name: "Running" });
  expect(runningSection.querySelector("svg[data-pose='working']")).not.toBeNull();
  expect(runningSection.querySelector(".moc-bee-wing-front")).toBeNull();

  // 1) 轻量活动事件直接原地修补 Running 卡片活动短语，零额外 swarm/view RPC。
  act(() => {
    (rpc as unknown as { handleMessage: (msg: unknown) => void }).handleMessage({
      jsonrpc: "2.0",
      method: "session/update",
      params: {
        session_id: "test",
        subscription_id: "sub-1",
        epoch: 1,
        seq: 2,
        update: {
          type: "swarm_activity_changed",
          swarm_id: "a",
          member: "author",
          activity: "Edit parser.rs",
        },
      },
    });
  });
  expect((await view.findAllByText("Edit parser.rs")).length).toBeGreaterThan(0);
  expect(call.mock.calls.filter(([m]) => m === "swarm/view")).toHaveLength(1);

  // 2) 窗口失焦期间收到新的 SwarmChanged 修订号，推迟到恢复聚焦后一次性补拉。
  act(() => {
    window.dispatchEvent(new Event("blur"));
  });
  const rev21: SwarmSummary = { ...baseSummary, revision: 21 };
  call.mockImplementation(async (method) => {
    if (method === "swarm/view")
      return { board: { ...liveBoard, summary: rev21 }, read_only: false };
    throw new Error(method);
  });
  act(() => {
    useTranscript.getState().mutate("test", (v) => {
      v.swarm = rev21;
    });
  });
  await new Promise((r) => setTimeout(r, 20));
  expect(call.mock.calls.filter(([m]) => m === "swarm/view")).toHaveLength(1);

  act(() => {
    window.dispatchEvent(new Event("focus"));
  });
  await waitFor(() => expect(call.mock.calls.filter(([m]) => m === "swarm/view")).toHaveLength(2));
  resetSubscriptionsForTest();
});
