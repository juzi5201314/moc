import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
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
import { historyAfter } from "./data";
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
