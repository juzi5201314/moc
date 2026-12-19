import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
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
import { useTranscript } from "@/store/transcript";
import { historyAfter } from "./data";
import { groupOverlapWarnings, parseEvidence, parseMemberReason } from "./overview-parts";
import { parseBriefPost, plainPreview } from "./post-body";
import { buildIndex, countAt } from "./replay";
import SwarmPanel from "./swarm-panel";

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
  vi.restoreAllMocks();
  useI18n.setState({ locale: initialLang });
});

it("观察者能核查完整简报，但不能操作名单或换模", async () => {
  useI18n.setState({ locale: "zh" });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ board, read_only: true });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );
  expect(await view.findByText(author.brief)).toBeTruthy();
  expect(view.queryByRole("button", { name: "Approve" })).toBeNull();
  expect(view.queryByRole("button", { name: /Model|Set by kind/ })).toBeNull();
  expect(call.mock.calls.map(([m]) => m)).toEqual(["swarm/view"]);
});
it("打开与关闭看板不触发开工；重连显示原版本，并锁定重复确认", async () => {
  useI18n.setState({ locale: "zh" });
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board, read_only: false };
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
  expect(await first.findByText(author.brief)).toBeTruthy();
  expect(first.getByRole("button", { name: "Set by kind · Execute" })).toBeTruthy();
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

it("挂起时可查看蜂巢和用量，只有确认后才恢复选中的中断成员", async () => {
  useI18n.setState({ locale: "zh" });
  const live = {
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
  fireEvent.click(view.getByRole("button", { name: "Usage" }));
  expect((await view.findByRole("region", { name: "Swarm subtotal" })).textContent).toContain(
    "12 tokens",
  );
  fireEvent.click(view.getByRole("button", { name: /Resume swarm/ }));
  fireEvent.click(view.getByRole("checkbox", { name: "@reader" }));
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

it("Overview 正确区分运行中单成员中断、已完成态、重叠聚合、错误折叠与里程碑展示", async () => {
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
    summary: { ...summary, phase: "running", paused: false, head: 10 },
    warnings: ["ui-hud ↔ ui-hud-fix: src/ui/hud.js", "ui-hud ↔ ui-hud-fix: src/ui/hud.css"],
    decisions: [
      { seq: 5, text: "core: [done] @coordinator 核心完成 `node --check`" },
      { seq: 9, text: "renderer: [done] @coordinator 渲染完成 #5" },
    ],
    recent: [{ seq: 10, text: "@ui-hud-fix · 正在验证修复" }],
    members: [
      board.members[0],
      {
        ...author,
        name: "core",
        session_id: "s-core",
        group: "core",
        status: "waiting",
        done: true,
      },
      {
        ...author,
        name: "ui-hud",
        session_id: "s-hud",
        group: "ui",
        status: "stopped",
        suspended: true,
        reason,
      },
      { ...author, name: "ui-hud-fix", session_id: "s-fix", group: "ui", status: "working" },
      { ...author, name: "monitor", kind: "monitor", session_id: "s-mon", status: "waiting" },
    ],
  };

  vi.spyOn(rpc, "call").mockResolvedValue({ board: runningBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  // 运行中仅单成员中断：不误报 Resume swarm，应展示 Recover · 1
  expect(await view.findByRole("button", { name: "Recover · 1" })).toBeTruthy();
  expect(view.queryByRole("button", { name: /Resume swarm/ })).toBeNull();

  // 业务团队网格含已完成态，且排除 monitor 等辅助角色
  expect(view.getByRole("button", { name: "@core · Done" })).toBeTruthy();
  expect(view.queryByRole("button", { name: /@monitor/ })).toBeNull();

  // Attention 可展开查看结构化诊断与相对路径变更
  const attention = view.getByRole("region", { name: "Attention" });
  fireEvent.click(within(attention).getByRole("button", { name: "Details" }));
  expect(within(attention).getByText("src/ui/hud.js")).toBeTruthy();

  // Overview 直接展示里程碑，且行内代码正确解析不裸露反引号
  expect(view.getByText("Milestones")).toBeTruthy();
  const codeTexts = Array.from(view.container.querySelectorAll("code")).map((el) => el.textContent);
  expect(codeTexts).toContain("node --check");
  expect(view.container.textContent).not.toContain("`node --check`");

  useTranscript.setState({ bySession: prevSessions });
});

it("运行态无中断时不显示 Batch model；Members 多选支持批量暂停与批量移除", async () => {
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
  expect(view.queryByRole("button", { name: /Batch model/ })).toBeNull();

  fireEvent.click(view.getByRole("button", { name: /Members/ }));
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

  fireEvent.click(view.getByRole("button", { name: "All members" }));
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

it("Board 默认倒序置顶最新帖、旧帖向下续页，且同作者不同收件人不合并也不孤立显示箭头", async () => {
  useI18n.setState({ locale: "zh" });
  const liveSummary: SwarmSummary = { ...summary, phase: "running", head: 4 };
  const liveBoard: SwarmBoard = {
    ...board,
    summary: liveSummary,
    decisions: [{ seq: 1, text: "coordinator: [done] 早期里程碑" }],
    members: [
      { ...board.members[0], processed: 2 },
      { ...author, name: "data-defs", session_id: "s-1", status: "working" },
      { ...author, name: "sim-war", session_id: "s-2", status: "working" },
    ],
  };
  const allPosts: SwarmMessage[] = [
    {
      seq: 1,
      at_ms: 1_000,
      author: "coordinator",
      channel: "main",
      text: "@data-defs 第一条任务",
      recipients: ["data-defs"],
      broadcast: false,
      control: false,
    },
    {
      seq: 2,
      at_ms: 2_000,
      author: "coordinator",
      channel: "main",
      text: "@data-defs 第二条补充",
      recipients: ["data-defs"],
      broadcast: false,
      control: false,
    },
    {
      seq: 3,
      at_ms: 3_000,
      author: "coordinator",
      channel: "main",
      text: "@sim-war 第三条任务",
      recipients: ["sim-war"],
      broadcast: false,
      control: false,
    },
    {
      seq: 4,
      at_ms: 4_000,
      author: "sim-war",
      channel: "main",
      text: "@coordinator 最新进度",
      recipients: ["coordinator"],
      broadcast: false,
      control: false,
    },
  ];

  vi.spyOn(rpc, "call").mockImplementation(async (method, rawArgs) => {
    if (method === "swarm/view") return { board: liveBoard, read_only: false };
    if (method === "swarm/messages") {
      const args = (rawArgs ?? {}) as { before?: number; since?: number };
      if (args.since !== undefined) {
        return { summary: liveSummary, messages: allPosts.slice(0, 2), more: false };
      }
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

  // 先从 Overview 跳转旧帖 #1，再点击 Board 导航应回到最新倒序视图
  const milestoneLink = await view.findByRole("button", { name: "#1" });
  fireEvent.click(milestoneLink);
  expect(await view.findByText("第一条任务")).toBeTruthy();

  fireEvent.click(view.getByRole("button", { name: /^Board/ }));
  expect(await view.findByText("最新进度")).toBeTruthy();

  const seqs = () =>
    Array.from(view.container.querySelectorAll("[data-seq]")).map((el) =>
      Number(el.getAttribute("data-seq")),
    );
  expect(seqs()).toEqual([4, 3]);

  // 向下续页加载更早消息：追加到底部并保持倒序 [4, 3, 2, 1]
  fireEvent.click(view.getByRole("button", { name: "Load older" }));
  expect(await view.findByText("第一条任务")).toBeTruthy();
  expect(seqs()).toEqual([4, 3, 2, 1]);

  // #3 (@coordinator -> @sim-war) 与 #2 (@coordinator -> @data-defs) 收件人不同：不能合并，均保留 @coordinator 与垂直居中对齐
  const post2 = view.container.querySelector('[data-seq="2"]') as HTMLElement;
  const post1 = view.container.querySelector('[data-seq="1"]') as HTMLElement;
  const header2 = post2.querySelector("header") as HTMLElement;
  const header1 = post1.querySelector("header") as HTMLElement;
  expect(header2.className).toContain("items-center");
  expect(header2.textContent).toContain("@coordinator");
  expect(header2.textContent).toContain("@data-defs");

  // #2 与 #1 同作者且同收件人 (@data-defs)：合并显示，不重复渲染孤立的 `-> @data-defs`
  expect(header1.textContent).not.toContain("@coordinator");
  expect(header1.textContent).not.toContain("@data-defs");
});

it("Members 展开长提示词时操作控件置顶、简报按 Markdown 排版并默认折叠", async () => {
  useI18n.setState({ locale: "zh" });
  const longBrief = [
    "工作区 /repo/app (共享文件系统)。纯静态 ESM、无构建、无 npm 依赖。",
    "【角色】renderer: 只写 `src/render/camera.js` 与 `src/render/renderer.js`。",
    "【camera.js】export class Camera { resize(w, h); screenToWorld(sx, sy); }",
    "【renderer.js】export class Renderer { constructor(canvas); async init(); }",
    "- init: 先创建 SpriteAtlas，尝试动态 import Three，失败自动回退 Canvas2D。",
    "- render: 渲染地形、建筑、单位与选中高亮，并维持 60fps。",
  ].join("\n");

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
      },
    ],
  };

  vi.spyOn(rpc, "call").mockResolvedValue({ board: runningBoard, read_only: false });
  const view = render(
    <TooltipProvider>
      <SwarmPanel sessionId="test" />
    </TooltipProvider>,
  );

  fireEvent.click(await view.findByRole("button", { name: /^Members/ }));
  const rowToggle = await view.findByRole("button", { name: /@renderer/ });
  // 折叠态副标题压平多行提示词与反引号，避免原始 Markdown 漏出
  expect(plainPreview(longBrief, 40)).not.toContain("\n");
  expect(plainPreview(longBrief, 80)).not.toContain("`");

  fireEvent.click(rowToggle);

  const modelPicker = await view.findByRole("button", { name: "Model · renderer" });
  const openSession = view.getByRole("button", { name: "Open session" });
  const expandBrief = view.getByRole("button", { name: "Full brief" });

  // 模型切换与会话操作位于 DOM 前方，不被长提示词顶出视口
  expect(
    modelPicker.compareDocumentPosition(expandBrief) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(
    openSession.compareDocumentPosition(expandBrief) & Node.DOCUMENT_POSITION_FOLLOWING,
  ).toBeTruthy();
  expect(expandBrief.getAttribute("aria-expanded")).toBe("false");

  // 简报支持中文【段标】与行内代码排版，默认折叠，点击后切换展开/收起
  const strongTexts = Array.from(view.container.querySelectorAll("strong")).map(
    (el) => el.textContent,
  );
  expect(strongTexts).toContain("【角色】");
  expect(strongTexts).toContain("【camera.js】");
  expect(view.container.querySelector(".max-h-24")).toBeTruthy();

  fireEvent.click(expandBrief);
  const collapseBrief = view.getByRole("button", { name: "Collapse" });
  expect(collapseBrief.getAttribute("aria-expanded")).toBe("true");
  expect(view.container.querySelector(".max-h-24")).toBeNull();

  fireEvent.click(collapseBrief);
  expect(view.getByRole("button", { name: "Full brief" }).getAttribute("aria-expanded")).toBe(
    "false",
  );
});

it("Board 结构化折叠成员启动简报帖，Overview 长目标在规划期亦可折叠", async () => {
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

  const longGoal = [
    "## 目标",
    "重构蜂群渲染与通信层，确保 **长提示词** 不再撑爆面板。",
    "- 保留完整信息并按需展开",
    "- 支持 `node --check` 离线验收",
  ].join("\n");

  const planningBoard: SwarmBoard = {
    ...board,
    goal: longGoal,
    summary: { ...summary, phase: "planning", head: 1 },
    members: [board.members[0], { ...author, name: "renderer", session_id: "s-1" }],
  };

  vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "swarm/view") return { board: planningBoard, read_only: false };
    if (method === "swarm/messages") {
      return {
        summary: planningBoard.summary,
        messages: [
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
        ],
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

  // Overview 长目标在 planning 阶段也能折叠，且已按 Markdown 排版
  const expandGoal = await view.findByRole("button", { name: "Expand" });
  expect(expandGoal.getAttribute("aria-expanded")).toBe("false");
  expect(view.container.textContent).not.toContain("**长提示词**");

  // 切到 Board：启动简报帖以结构化 Brief 卡片展示，不裸露原始 Write scope Rust 调试数组
  fireEvent.click(view.getByRole("button", { name: /^Board/ }));
  const fullBriefBtn = await view.findByRole("button", { name: "Full brief" });
  expect(view.container.textContent).toContain("2 paths");
  expect(view.container.textContent).not.toContain("Write scope (not a lock):");

  fireEvent.click(fullBriefBtn);
  expect(view.getByText("src/render/camera.js")).toBeTruthy();
  expect(view.getByText("node --check 通过")).toBeTruthy();
});
