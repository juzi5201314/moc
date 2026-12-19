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
  feedback: "",
  preferences: "",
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

it("Overview 正确区分运行中单成员中断、已完成态、重叠聚合、错误折叠与 Narrator 富文本", async () => {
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
      { seq: 5, text: "core: [done] @coordinator 核心完成" },
      { seq: 9, text: "renderer: [done] @coordinator 渲染完成" },
    ],
    recent: [{ seq: 10, text: "@ui-hud-fix · 正在验证修复" }],
    narration: {
      through: 10,
      overview: "- 第一项：核对 `DEFS` 并引用 #9",
      threads: [{ seq: 5, text: "自检 `node --check` 并引用 #9" }],
      receipt: "",
    },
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
      { ...author, name: "narrator", kind: "narrator", session_id: "s-nar", status: "waiting" },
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

  // 业务团队网格含已完成态，且排除 narrator
  expect(view.getByRole("button", { name: "@core · Done" })).toBeTruthy();
  expect(view.queryByRole("button", { name: /@narrator/ })).toBeNull();

  // Attention 可展开查看结构化诊断与相对路径变更
  const attention = view.getByRole("region", { name: "Attention" });
  fireEvent.click(within(attention).getByRole("button", { name: "Details" }));
  expect(within(attention).getByText("src/ui/hud.js")).toBeTruthy();

  // Narrator 正文列表与线程内行内代码/引用均正确解析，不裸露反引号
  const narrator = view.getByRole("region", { name: "Narrator" });
  expect(narrator.querySelector("ul li")).toBeTruthy();
  expect(narrator.querySelectorAll("code").length).toBeGreaterThanOrEqual(2);
  expect(narrator.textContent).not.toContain("`node --check`");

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
