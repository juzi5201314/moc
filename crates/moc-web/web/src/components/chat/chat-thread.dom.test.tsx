import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { BRIEF_BODY_ROWS } from "@/lib/tool-view";
import {
  applyUpdate,
  createView,
  entriesToBlocks,
  hydrateLiveOperation,
} from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { JobInfo, SessionInfo, SessionUpdate, TranscriptEntry } from "@/protocol/types";
import * as actions from "@/store/actions";
import { useConnection } from "@/store/connection";
import * as fileActions from "@/store/files";
import * as lifecycle from "@/store/lifecycle";
import { usePrefs } from "@/store/prefs";
import { useSubscriptions } from "@/store/subscriptions";
import {
  getThreadScroll,
  resolveInitialScrollOffset,
  saveThreadScroll,
} from "@/store/thread-scroll";
import { attentionCount, useTranscript } from "@/store/transcript";
import { useUi } from "@/store/ui";
import { ChatThread } from "./chat-thread";
import { HistoryWorkContent } from "./history-content";
import { NoteBlockCard } from "./note-block";
import { ThreadViewport } from "./thread-window";

const info: SessionInfo = {
  id: "copy-reply",
  title: "回复复制",
  model: "test/model",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/tmp",
  created_at_ms: 0,
  updated_at_ms: 0,
};

const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
const { toolDetail, widgets, workCollapse } = usePrefs.getState();
const locale = useI18n.getState().locale;

it("计划卡只提供查看入口，归档后仅移除待审计数", () => {
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  const plan = {
    plan_id: "plan-toggle",
    title: "历史计划",
    path: "local://plan-toggle.md",
    markdown: "# 计划正文",
    version: 1,
    status: "submitted" as const,
  };
  applyUpdate(view, { type: "plan_submitted", plan });
  useTranscript.setState({
    bySession: { [info.id]: view },
    asks: {
      [info.id]: [
        { request_id: "ask-1", prompt_id: "prompt-1", session_id: info.id, questions: [] },
      ],
    },
  });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  expect(attentionCount(useTranscript.getState(), info.id)).toBe(2);
  expect(thread.queryByRole("button", { name: /Dismiss|Restore/ })).toBeNull();
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      applyUpdate(current, { type: "plan_updated", plan: { ...plan, status: "archived" } });
    }),
  );
  expect(thread.getByRole("button", { name: "View plan" })).toBeTruthy();
  expect(thread.queryByRole("button", { name: /Dismiss|Restore/ })).toBeNull();
  expect(attentionCount(useTranscript.getState(), info.id)).toBe(1);
  expect(
    useTranscript.getState().bySession[info.id].blocks.filter((block) => block.kind === "plan"),
  ).toHaveLength(1);
  thread.unmount();
});

it.each([false, true])("计划批注只显示意见，点击行号查看引文（回放=%s）", (history) => {
  mockThreadResize();
  const writeText = vi.fn();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const original = "- **明确例外**：".repeat(100);
  const prompt = [
    "Review notes for plan plan_1 (v1: 权限继承) at local://plan_1.md. Revise only what the notes request and keep the rest intact. Apply fenced `suggestion` blocks verbatim for the quoted lines. Read the plan file for anchors, update with plan(edits) or plan(markdown), then call exit_plan.",
    `### 1. Lines 17-17\nOriginal:\n> ${original}\nNote:\n保留这句提示。`,
    "### 2. Lines 20-21\nOriginal:\n> 甲\n> 乙\nNote:\n```suggestion\n改为丙\n```",
    "### Overall\n其余不变。\n",
  ].join("\n\n");
  const view = createView(info);
  if (history) {
    view.blocks = entriesToBlocks([
      { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: prompt }] } },
    ]);
  }
  useTranscript.setState({ bySession: { [info.id]: view } });
  if (!history) useTranscript.getState().localUser(info.id, prompt, [], []);
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const bubble = thread.container.querySelector("[data-turn-rail-bubble]");
  expect(bubble?.textContent).not.toMatch(/Review notes|local:\/\/|Original:|明确例外|```|Expand/);
  expect(thread.getByText("保留这句提示。")).toBeTruthy();
  expect(thread.getByText("改为丙")).toBeTruthy();
  expect(thread.getByText("其余不变。")).toBeTruthy();
  fireEvent.click(thread.getByRole("button", { name: "L17", expanded: false }));
  expect(thread.getByText(original)).toBeTruthy();
  expect(thread.getByRole("button", { name: "L20–21", expanded: false })).toBeTruthy();
  fireEvent.click(thread.getByRole("button", { name: "Copy" }));
  expect(writeText).toHaveBeenCalledWith(
    "L17\n保留这句提示。\n\nL20–21\n```suggestion\n改为丙\n```\n\n其余不变。",
  );
  expect(useTranscript.getState().bySession[info.id].blocks[0]).toMatchObject({ text: prompt });
  thread.unmount();
});

it("新会话的计划执行指令显示为只读气泡，不能回退或分叉编辑", () => {
  mockThreadResize();
  const view = createView(info);
  const text = "Read the approved plan at local://plan_1.md in full, then implement it.";
  view.blocks = entriesToBlocks([
    {
      id: "start",
      at_ms: 1,
      plan_execution: true,
      plan_execution_start: true,
      message: { role: "User", content: [{ Text: text }] },
    },
  ]);
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  expect(thread.container.querySelector("[data-turn-rail-bubble]")?.textContent).toContain(
    "Read the approved plan",
  );
  expect(thread.queryByRole("button", { name: "Rewind chat & edit" })).toBeNull();
  expect(thread.queryByRole("button", { name: "Fork & edit" })).toBeNull();
  thread.unmount();
});

it("同一条提问下审批前后的工作各自折叠，续跑、交付与回放都不跨过计划卡", () => {
  usePrefs.setState({ workCollapse: "all" });
  mockThreadResize();
  const plan = {
    plan_id: "plan_2",
    version: 2,
    title: "直连方案",
    path: "local://plan_2.md",
    markdown: "# 直连方案",
    status: "submitted" as const,
  };
  const entries: TranscriptEntry[] = [
    { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "出计划" }] } },
    {
      id: "a",
      at_ms: 4000,
      message: {
        role: "Assistant",
        content: [{ ToolCall: { id: "submit", name: "exit_plan", arguments: "{}" } }],
      },
    },
    {
      id: "result",
      at_ms: 5000,
      finish_reason: "Stop",
      message: {
        role: "Tool",
        content: [
          {
            ToolResult: {
              tool_call_id: "submit",
              content: "Plan plan_2 (v2) is ready for review at local://plan_2.md.",
              is_error: false,
            },
          },
        ],
      },
    },
  ];
  const view = createView(info);
  view.blocks = entriesToBlocks(entries.slice(0, 2));
  applyUpdate(view, { type: "plan_submitted", plan }, 5000);
  view.blocks.push({ kind: "footer", id: "submitted", atMs: 5000, finishReason: "Stop" });
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const first = thread.getByRole("button", { name: "Worked 5s" });
  const card = thread.getByText(plan.title);
  const ordered = (...nodes: Element[]) => {
    for (let i = 1; i < nodes.length; i++) {
      expect(
        nodes[i - 1].compareDocumentPosition(nodes[i]) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
  };
  ordered(first, card);
  const mutate = (run: (current: typeof view) => void) =>
    act(() => useTranscript.getState().mutate(info.id, run));
  mutate((current) => {
    applyUpdate(current, { type: "plan_updated", plan: { ...plan, status: "approved" } });
    applyUpdate(
      current,
      { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 90_000 },
      90_000,
    );
    applyUpdate(
      current,
      {
        type: "assistant_delta",
        prompt_id: "p",
        delta: { type: "reasoning", delta: "执行中" },
      },
      91_000,
    );
  });
  expect(thread.queryByRole("button", { name: "Worked 5s" })).toBe(first);
  ordered(first, card, thread.getByRole("button", { name: /^执行中/, expanded: true }));
  mutate((current) => {
    applyUpdate(
      current,
      {
        type: "prompt_finished",
        prompt_id: "p",
        finish_reason: "Stop",
        message: { role: "Assistant", content: [{ Text: "执行完成" }] },
        usage: { input_tokens: 1, output_tokens: 1 },
      },
      94_000,
    );
  });
  const check = () => {
    expect(thread.getAllByRole("button", { name: /^Worked/ })).toHaveLength(2);
    ordered(
      thread.getByRole("button", { name: "Worked 5s" }),
      thread.getByText(plan.title),
      thread.getByRole("button", { name: "Worked 4s" }),
      thread.getByText("执行完成"),
    );
  };
  check();
  entries.push(
    { id: "execute", at_ms: 90_000, plan_execution: true, message: { role: "User", content: [] } },
    {
      id: "progress",
      at_ms: 91_000,
      message: { role: "Assistant", content: [{ Text: "正在实施" }] },
      response: { model: "m", text_spans: [{ start_ms: 91_000, end_ms: 92_000 }] },
    },
    {
      id: "answer",
      at_ms: 95_000,
      message: {
        role: "Assistant",
        content: [{ Reasoning: { Text: { text: "执行中" } } }, { Text: "执行完成" }],
      },
      response: { model: "m", text_spans: [{ start_ms: 94_000, end_ms: 95_000 }] },
      finish_reason: "Stop",
    },
  );
  mutate((current) => {
    current.blocks = entriesToBlocks(entries, [], "restored");
  });
  check();
  expect(thread.queryByText("正在实施")).toBeNull();
  fireEvent.click(thread.getByRole("button", { name: "Worked 4s" }));
  ordered(thread.getByText(plan.title), thread.getByText("正在实施"), thread.getByText("执行完成"));
  thread.unmount();
});

it("执行、收尾与回放都在常显提醒处切段，延迟的后台异常排在答复后", () => {
  usePrefs.setState({ workCollapse: "all" });
  mockThreadResize();
  const view = createView(info);
  const notice = {
    model: "m",
    summary: "上游计量异常",
    signals: ["upstream_tokens"],
    wave_id: "wave",
  };
  const job: JobInfo = {
    job_id: "late",
    tool_call_id: "cmd",
    command: "build",
    description: "后台构建",
    lifecycle: "monitored",
    origin: "explicit",
    status: "timed_out",
    stalled: false,
    output_elided: false,
    started_at_ms: 1000,
    duration_ms: 11_000,
    log_uri: "artifact://jobs/late.log",
  };
  const thought = (id: string, at_ms: number): TranscriptEntry => ({
    id,
    at_ms,
    message: { role: "Assistant", content: [{ Reasoning: { Text: { text: id } } }] },
  });
  const entries: TranscriptEntry[] = [
    { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "检查" }] } },
    thought("前段", 1000),
    { id: "warning", at_ms: 3000, degradation: notice, message: { role: "Custom", content: [] } },
    thought("后段", 4000),
    {
      id: "reply",
      at_ms: 9000,
      finish_reason: "Stop",
      message: { role: "Assistant", content: [{ Text: "检查完毕" }] },
      response: { model: "m", text_spans: [{ start_ms: 8000, end_ms: 9000 }] },
    },
    { id: "late", at_ms: 12_000, job_notice: job, message: { role: "Custom", content: [] } },
  ];
  view.blocks = entriesToBlocks(entries.slice(0, 2));
  applyUpdate(view, { type: "degradation_notice", entry_id: "warning", at_ms: 3000, notice });
  view.blocks.push(...entriesToBlocks([entries[3]], [], "next"));
  view.running = true;
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const check = () => {
    const [first, second, late] = thread.getAllByRole("button", { name: /^(Worked|Process)/ });
    expect(first).toBeTruthy();
    expect(second).toBeTruthy();
    const warning = thread.getByText(notice.summary, { exact: false });
    expect(first.compareDocumentPosition(warning) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(warning.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const reply = thread.getByText("检查完毕");
    expect(second.compareDocumentPosition(reply) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(reply.compareDocumentPosition(late) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(late);
    expect(thread.getByText("后台构建")).toBeTruthy();
  };
  expect(thread.getByRole("button", { name: "Worked 3s" })).toBeTruthy();
  expect(thread.getByRole("button", { name: /^Working/, expanded: true })).toBeTruthy();
  expect(thread.getByRole("button", { name: "Thought 后段" })).toBeTruthy();
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      current.running = false;
      current.blocks.push(...entriesToBlocks([entries[4]], [], "response"));
      applyUpdate(current, { type: "job_finished", job });
    }),
  );
  check();
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      current.blocks = entriesToBlocks(entries, [], "replay");
    }),
  );
  check();
  thread.unmount();
});
it("提示结束轮换历史窗口时，工作中的便签不会被挪到回复之后", async () => {
  mockHistoryIntersection();
  const user = (i: number): TranscriptEntry => ({
    id: `question-${i}`,
    at_ms: i * 10_000,
    message: { role: "User", content: [{ Text: `问题 ${i}` }] },
  });
  const work = (id: string, at_ms: number): TranscriptEntry => ({
    id,
    at_ms,
    message: { role: "Assistant", content: [{ Reasoning: { Text: { text: id } } }] },
    response: { model: "m", block_ids: [id] },
  });
  const before = work("before-note", 1000);
  const after = work("after-note", 4000);
  const answer: TranscriptEntry = {
    id: "answer",
    at_ms: 7000,
    message: { role: "Assistant", content: [{ Text: "首轮回复" }] },
    response: { model: "m", text_spans: [{ start_ms: 6000, end_ms: 7000 }] },
  };
  const tail = Array.from({ length: 7 }, (_, i) => user(i + 1));
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.blocks = entriesToBlocks([user(0), before, after, answer, ...tail]);
    view.blocks.splice(2, 0, {
      kind: "note",
      id: "in-work",
      command: "/session",
      text: "会话信息",
      tone: "info",
      atMs: 2000,
    });
  });
  vi.spyOn(rpc, "call").mockImplementation(async (_, params) => {
    const target = (params as { target?: { kind: string } }).target;
    if (!target)
      return { type: "page", page: { entries: tail, has_more: true, chat: { earlier_turns: 1 } } };
    if (target.kind === "work")
      return { type: "view", payload: { kind: "work", entries: [before, after], chat: {} } };
    return {
      type: "view",
      payload: {
        kind: "turns",
        entries: [user(0), answer],
        chat: {
          folded_work: {
            answer: { first_id: before.id, last_id: answer.id, at_ms: 1000, has_text: false },
          },
        },
      },
    };
  });
  await lifecycle.syncEntryIds(info.id);
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    const reply = await thread.findByText("首轮回复");
    const note = await thread.findByRole("button", { name: /\/session/ });
    expect(note.compareDocumentPosition(reply) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const folds = await thread.findAllByRole("button", { name: /^Worked/ });
    expect(folds).toHaveLength(2);
    expect(folds[0].compareDocumentPosition(note) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(note.compareDocumentPosition(folds[1]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.click(note);
    expect(note.getAttribute("aria-expanded")).toBe("false");
  } finally {
    thread.unmount();
    store.drop(info.id);
  }
});
it.each([
  [false, 1, false],
  [true, 1, false],
  [false, 2, false],
  [true, 2, false],
  [false, 1, true],
] as const)("后台异常折叠：回放=%s，数量=%s，进行中=%s", async (history, issues, live) => {
  usePrefs.setState({ workCollapse: "all" });
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const openLog = vi.spyOn(fileActions, "openFile").mockImplementation(() => {});
  const view = createView(info);
  const entries: TranscriptEntry[] = [
    { id: "user", at_ms: 0, message: { role: "User", content: [{ Text: "检查项目" }] } },
  ];
  view.blocks = entriesToBlocks(entries);
  for (const [index, lifecycle, status, code, signal, description] of [
    [1, "persistent", "exited", 0, null, "启动浏览器"],
    [2, "monitored", "timed_out", null, null, "检查构建"],
    [3, "monitored", "exited", 0, null, "运行测试"],
    [4, "monitored", "killed", null, null, "启动开发服务"],
    [5, "monitored", "exited", 127, null, "检查脚本"],
  ] as const) {
    if (issues === 1 && index === 2) continue;
    const job: JobInfo = {
      job_id: `job_${index}`,
      tool_call_id: `bash_${index}`,
      command: "/private/internal/command --secret",
      description,
      status,
      exit_code: code,
      signal,
      lifecycle,
      origin: "explicit",
      stalled: false,
      output_elided: false,
      started_at_ms: 1,
      duration_ms: 27,
      log_uri: `artifact://jobs/job_${index}.log`,
    };
    const body =
      "<system-reminder>Background job: Output tail: \\u001b[1m INTERNAL Full output</system-reminder>";
    entries.push({
      id: `entry_${index}`,
      at_ms: 28,
      job_notice: job,
      message: { role: "Custom", content: [{ Text: body }] },
    });
    applyUpdate(view, { type: "job_finished", job });
    applyUpdate(view, { type: "job_notified", entry_id: `entry_${index}`, at_ms: 28, job, body });
  }
  if (history) view.blocks = entriesToBlocks(entries);
  view.running = live;
  if (!live) {
    view.blocks.push(
      { kind: "text", id: "answer", text: "检查完成" },
      { kind: "footer", id: "footer", finishReason: "Stop", atMs: 30 },
    );
  }
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  if (live) {
    expect(thread.getByText("启动浏览器")).toBeTruthy();
    fireEvent.click(thread.getByRole("button", { name: /^Working/ }));
  }
  await waitFor(() => {
    expect(thread.queryByText("启动浏览器")).toBeNull();
    expect(thread.queryByText("View log")).toBeNull();
    expect(thread.queryByText("2 issues")).toBeNull();
  });
  fireEvent.click(thread.getByRole("button", { name: live ? /^Working/ : /^Worked/ }));
  if (issues === 2) {
    expect(thread.getByText("2 issues")).toBeTruthy();
    expect(thread.queryByText("启动浏览器")).toBeNull();
    const groupButton = thread.getByRole("button", { name: /Background tasks.*2 issues/ });
    // 聚合头只应保留一个左侧 chevron，避免与 RowHeader 内置箭头重复。
    expect(groupButton.querySelectorAll("svg")).toHaveLength(1);
    fireEvent.click(groupButton);
    expect(thread.getByText("timed out")).toBeTruthy();
  }
  expect(thread.getByText("启动浏览器")).toBeTruthy();
  expect(thread.getByText("exited unexpectedly · exit 0")).toBeTruthy();
  expect(thread.getAllByText("View log")).toHaveLength(issues);
  expect(thread.container.textContent).not.toMatch(
    /INTERNAL|Output tail|Full output|private|job_1|运行测试|启动开发服务|检查脚本|unknown/,
  );
  fireEvent.click(thread.getByRole("button", { name: "查看 启动浏览器 的日志" }));
  expect(openLog).toHaveBeenCalledWith(info.id, {
    kind: "resource",
    uri: "artifact://jobs/job_1.log",
  });
  thread.unmount();
});
it("已完成的回复以静态 Markdown 渲染并保留语义内容", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "question", text: "解释这段代码", images: [], atMs: 0 },
    {
      kind: "text",
      id: "answer",
      text: "**完整答案**与 `代码`。",
    },
    { kind: "footer", id: "footer", finishReason: "Stop", atMs: 1 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );

  await waitFor(() => {
    const prose = thread.container.querySelector(".moc-prose");
    expect(prose?.querySelector('[data-streamdown="strong"]')?.textContent).toBe("完整答案");
    expect(prose?.querySelector('[data-streamdown="inline-code"]')?.textContent).toBe("代码");
  });
  thread.unmount();
});
it("连接退避在首个生成块之前显示单行重试倒计时及原因，多行详情默认折叠", async () => {
  vi.spyOn(Date, "now").mockReturnValue(1000);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [{ kind: "user", id: "question", text: "你好", images: [], atMs: 0 }];
  applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
  applyUpdate(view, {
    type: "generation_retry",
    prompt_id: "p",
    message: "60.0s 后重试（2/10）· 网络传输失败: http://127.0.0.1:1",
    retry_in_ms: 60000,
    attempt: 2,
    max_attempts: 10,
    reason: "网络传输失败: http://127.0.0.1:1",
  });
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(thread.getByText("Retry in 60.0s (2/10)")).toBeTruthy();
  expect(thread.container.textContent).toContain("网络传输失败: http://127.0.0.1:1");
  expect(thread.queryByRole("button", { name: "Details" })).toBeNull();
  expect(view.running).toBe(true);
  expect(view.blocks.filter((block) => block.kind === "status")).toMatchObject([{ tone: "warn" }]);
  thread.unmount();
});

afterEach(() => {
  vi.useRealTimers();
  useI18n.setState({ locale });
  useTranscript.getState().drop(info.id);
  usePrefs.setState({ toolDetail, widgets, workCollapse });
  if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard);
  else Reflect.deleteProperty(navigator, "clipboard");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("连接重试不收起工作段，等待时手动收起后恢复生成也不自动展开", () => {
  mockThreadResize();
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "question", text: "检查项目", images: [], atMs: 0 },
    { kind: "reasoning", id: "thought", text: "检查依赖", atMs: 1000, durationMs: 2000 },
  ];
  applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const work = thread.getByRole("button", { name: /^Working/, expanded: true });
  const update = (event: SessionUpdate) =>
    act(() => useTranscript.getState().mutate(info.id, (current) => applyUpdate(current, event)));

  update({ type: "generation_retry", prompt_id: "p", message: "连接中断", retry_in_ms: 5000 });
  expect(work.getAttribute("aria-expanded")).toBe("true");
  expect(thread.getByRole("button", { name: /Retrying/ })).toBe(work);
  fireEvent.click(work);
  expect(thread.getByText(/连接中断/)).toBeTruthy();
  update({ type: "generation_started", prompt_id: "p" });
  expect(thread.queryByText(/连接中断/)).toBeNull();
  expect(work.isConnected).toBe(true);
  expect(work.getAttribute("aria-expanded")).toBe("false");
  thread.unmount();
});

it("连续重试复用同一行，结构化与旧文案倒计时均准确更新并在恢复生成后移除", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  for (const language of ["zh", "en"] as const) {
    useI18n.setState({ locale: language });
    const view = createView(info);
    view.blocks = [{ kind: "user", id: "question", text: "你好", images: [], atMs: 0 }];
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
    const message = (attempt: number) =>
      language === "zh"
        ? `99.0s 后重试（${attempt}/10）· 原因 ${attempt}`
        : `Retrying in 99.0s (${attempt}/10) · Reason ${attempt}`;
    const expected = (attempt: number, seconds: string) =>
      message(attempt).replace("99.0", seconds);
    applyUpdate(view, {
      type: "generation_retry",
      prompt_id: "p",
      message: message(2),
      retry_in_ms: 2500,
    });
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    const notice = thread.getByText(expected(2, "2.5"));
    // 确认不再出现与原倒计时矛盾的额外 "Retry in ..." 追加行。
    expect(thread.queryByText(/^Retry in/)).toBeNull();
    await act(async () => {
      vi.advanceTimersByTime(1000);
    });
    expect(thread.getByText(expected(2, "1.5"))).toBe(notice);
    for (let attempt = 3; attempt <= 8; attempt++) {
      await act(async () => {
        useTranscript.getState().mutate(info.id, (current) => {
          applyUpdate(current, {
            type: "generation_retry",
            prompt_id: "p",
            message: message(attempt),
            retry_in_ms: 2500,
          });
        });
      });
      expect(thread.getByText(expected(attempt, "2.5"))).toBe(notice);
    }
    expect(
      useTranscript.getState().bySession[info.id].blocks.filter((block) => block.kind === "status"),
    ).toHaveLength(1);
    await act(async () => {
      vi.advanceTimersByTime(5000);
    });
    expect(thread.getByText(expected(8, "0.0"))).toBe(notice);
    await act(async () => {
      useTranscript
        .getState()
        .mutate(info.id, (current) =>
          applyUpdate(current, { type: "generation_started", prompt_id: "p" }),
        );
    });
    expect(notice.isConnected).toBe(false);
    thread.unmount();
  }
});

it("多行终态错误默认只显示摘要行，点击 Details 后展开完整诊断与建议", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "question", text: "你好", images: [], atMs: 0 },
    {
      kind: "status",
      id: "err-1",
      tone: "error",
      text: "HTTP 502 网关收到无效上游响应（共尝试 10 次）\n上游消息：error code: 502 (code=internal_server_error)\n排查建议：检查网关状态。",
    },
  ];
  view.running = false;
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(thread.getByText("HTTP 502 网关收到无效上游响应（共尝试 10 次）")).toBeTruthy();
  expect(thread.queryByText(/error code: 502/)).toBeNull();
  fireEvent.click(thread.getByRole("button", { name: "Details" }));
  expect(thread.getByText(/error code: 502/)).toBeTruthy();
  expect(thread.getByText(/排查建议：检查网关状态。/)).toBeTruthy();
  thread.unmount();
});

it("空原因及零等待也显示倒计时，取消或 RPC 失败会移除重试卡片", async () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useI18n.setState({ locale: "zh" });
  for (const failed of [false, true]) {
    const view = createView(info);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
    applyUpdate(view, { type: "generation_retry", prompt_id: "p", message: "", retry_in_ms: 0 });
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    expect(thread.getByText("Retry in 0.0s")).toBeTruthy();
    await act(async () => {
      if (failed) useTranscript.getState().failPrompt(info.id);
      else
        useTranscript.getState().mutate(info.id, (current) =>
          applyUpdate(current, {
            type: "prompt_finished",
            prompt_id: "p",
            message: { role: "Assistant", content: [] },
            finish_reason: "Cancelled",
            usage: { input_tokens: 0, output_tokens: 0 },
          }),
        );
    });
    expect(thread.queryByText("Retry in 0.0s")).toBeNull();
    expect(useTranscript.getState().bySession[info.id].running).toBe(false);
    thread.unmount();
  }
});

it("处理摘要在中英文中插入耗时，缺少耗时或异常结束时仍正常显示", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  for (const language of ["zh", "en"] as const) {
    useI18n.setState({ locale: language });
    for (const durationMs of [23_000, 0, undefined, null]) {
      const view = createView(info);
      view.blocks = [
        { kind: "reasoning", id: "thinking", text: "处理过程" },
        { kind: "text", id: "reply", text: "回复" },
      ];
      if (durationMs !== null) {
        view.blocks.push({
          kind: "footer",
          id: "footer",
          atMs: 1,
          durationMs,
          finishReason: "Stop",
        });
      }
      useTranscript.setState({ bySession: { [info.id]: view } });
      const thread = render(
        <TooltipProvider>
          <ChatThread sessionId={info.id} />
        </TooltipProvider>,
      );
      await act(async () => {});
      const expected = durationMs == null ? "Process" : `Worked ${durationMs / 1000}s`;
      expect(thread.getByText(expected)).toBeTruthy();
      expect(thread.container.textContent).not.toContain("{n}");
      thread.unmount();
    }
  }
});

it("用户 shell 独立展示且不折叠上一轮最终回复", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  usePrefs.setState({ toolDetail: "brief" });
  const view = createView(info);
  view.blocks = [
    { kind: "text", id: "answer", text: "上一轮最终回复" },
    { kind: "footer", id: "footer", atMs: 2, finishReason: "Stop" },
    { kind: "bash", id: "shell", command: "printf BASH-CHECK", output: "BASH-CHECK", atMs: 3 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(thread.getByText("上一轮最终回复")).toBeTruthy();
  expect(thread.getByText("BASH-CHECK")).toBeTruthy();
  expect(thread.queryByRole("button", { name: "Retry" })).toBeNull();
  thread.unmount();
});

it("虚拟轮次以布局偏移定位，展开过程中的工具标题在正文之前", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  usePrefs.setState({ toolDetail: "brief", workCollapse: "all" });
  for (const rows of [0, 2, 80]) {
    const view = createView({ ...info, id: `${info.id}-tool-body-${rows}` });
    view.blocks = [
      {
        kind: "tool",
        id: "tool",
        toolCallId: "tool",
        name: "bash",
        arguments: '{"command":"printf CHECK"}',
        status: "completed",
        result: Array.from({ length: rows }, (_, i) => `CHECK-${i}`).join("\n"),
        isError: rows === 0,
        images: [],
        children: [],
        awaitingPermission: false,
      },
      { kind: "text", id: "answer", text: "最终回复" },
      { kind: "footer", id: "footer", atMs: 2, finishReason: "Stop" },
    ];
    useTranscript.setState({ bySession: { [view.info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={view.info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    fireEvent.click(thread.getByRole("button", { name: /Process/ }));
    const toggle = thread.getByRole("button", { name: /printf CHECK/ });
    const header = toggle.parentElement;
    if (!header) throw new Error("缺少工具标题行");
    const row = header.closest<HTMLElement>("[data-index]");
    expect(row?.parentElement?.style.top).toBe("32px");
    expect(row?.parentElement?.style.transform).toBe("");
    expect(row?.style.transform).toBe("");
    expect(header.classList.contains("sticky")).toBe(true);
    expect(header.parentElement?.firstElementChild).toBe(header);
    if (rows > 0) {
      fireEvent.click(toggle);
      expect(thread.container.textContent).toContain("CHECK-0");
      expect(header.parentElement?.firstElementChild).toBe(header);
    }
    thread.unmount();
  }
});

function mockHistoryIntersection() {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  let intersect: (visible: boolean) => void = () => {};
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(callback: IntersectionObserverCallback) {
        intersect = (visible) =>
          callback([{ isIntersecting: visible } as IntersectionObserverEntry], this as never);
      }
      observe() {}
      disconnect() {}
    },
  );
  return (visible = true) => intersect(visible);
}

it("同一游标只自动加载一次，手动加载不受限，预取用尽后继续上滚能恢复", async () => {
  const intersect = mockHistoryIntersection();
  const history = { ...info, id: "prefetch-budget" };
  const view = createView(history);
  view.hasMore = true;
  view.beforeEntryId = "older";
  view.blocks = [{ kind: "text", id: "short", text: "同一轮的内容" }];
  useTranscript.setState({ bySession: { [history.id]: view } });
  const load = vi.spyOn(lifecycle, "loadOlder").mockResolvedValue(undefined);
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={history.id} />
    </TooltipProvider>,
  );
  try {
    await act(async () => intersect());
    await act(async () => {
      useTranscript.getState().mutate(history.id, (draft) => {
        draft.loadingOlder = true;
      });
    });
    await act(async () => {
      useTranscript.getState().mutate(history.id, (draft) => {
        draft.loadingOlder = false;
      });
    });
    await act(async () => intersect());
    expect(load).toHaveBeenCalledTimes(1);
    fireEvent.click(thread.getByRole("button", { name: /load earlier|load older/i }));
    expect(load).toHaveBeenCalledTimes(2);
    for (let i = 1; i <= 4; i++) {
      act(() => {
        useTranscript.getState().mutate(history.id, (draft) => {
          draft.beforeEntryId = `older-${i}`;
        });
      });
      await act(async () => intersect());
    }
    expect(load).toHaveBeenCalledTimes(5);
    const scroller = thread.container.querySelector('[role="log"] > .overflow-auto');
    if (!scroller) throw new Error("缺少滚动容器");
    fireEvent.wheel(scroller, { deltaY: -100 });
    expect(load).toHaveBeenCalledTimes(6);
  } finally {
    thread.unmount();
    load.mockRestore();
  }
});

it("半轮首屏可从刻度直达两次提问，补读期间保持当前块位置而非整轮底部", async () => {
  mockHistoryIntersection();
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.historyWindow = {
      beforeId: "second",
      count: 1,
      outline: [{ entry_id: "first", prompt: "第一问", at_ms: 1, turn_offset: 0 }],
    };
    view.hasMore = true;
    view.partialUserId = "second";
    view.beforeEntryId = "tail";
    view.blocks = [
      { kind: "user", id: "u", entryId: "second", text: "第二问", images: [], atMs: 2 },
      { kind: "text", id: "tail", text: "当前段落" },
    ];
  });
  const user = (id: string, text: string) => ({
    id,
    at_ms: 1,
    message: { role: "User", content: [{ Text: text }] },
  });
  vi.spyOn(rpc, "call").mockImplementation(async (_method, params) => {
    if ("target" in (params as object)) {
      expect(params).toMatchObject({ target: { kind: "turns", before_id: "second", offset: 0 } });
      return {
        type: "view",
        payload: { kind: "turns", entries: [user("first", "第一问")], chat: {} },
      };
    }
    return {
      type: "page",
      page: {
        has_more: true,
        entries: [
          user("second", "第二问"),
          {
            id: "middle",
            at_ms: 3,
            message: { role: "Assistant", content: [{ Text: "补回段落" }] },
          },
        ],
      },
    };
  });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const root = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
  if (!root) throw new Error("缺少滚动容器");
  try {
    const ticks = thread.container.querySelectorAll("[data-rail-index]");
    expect(ticks).toHaveLength(2);
    await thread.findByText("第一问");
    for (const [index, id] of ["first", "second"].entries()) {
      fireEvent.click(ticks[index]);
      expect(root.querySelector(`[data-turn-rail-key="entry:${id}"] .moc-jump-flash`)).toBeTruthy();
    }
    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
    const row = thread.getByText("当前段落").closest<HTMLElement>("[data-index]");
    if (!row) throw new Error("缺少续接轮");
    let prefix = 600;
    root.scrollTop = 1300;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      const added = row.querySelector("[data-history-gap]") ? 0 : prefix;
      if (this === row) return new DOMRect(0, 400 - root.scrollTop, 760, 3000 + added * 2);
      if (this.hasAttribute("data-history-gap")) return new DOMRect(0, -500, 760, 28);
      if (this.hasAttribute("data-thread-item") && this.textContent === "当前段落") {
        return new DOMRect(0, 1280 + added - root.scrollTop, 760, 500);
      }
      return new DOMRect();
    });
    await act(async () => lifecycle.loadOlder(info.id));
    expect(thread.getByText("补回段落")).toBeTruthy();
    expect(root.scrollTop).toBe(1900);
    prefix = 1100;
    act(() => vi.advanceTimersToNextFrame());
    expect(root.scrollTop).toBe(2400);
    fireEvent.wheel(root, { deltaY: -100 });
    root.scrollTop = 2300;
    act(() => vi.advanceTimersToNextFrame());
    expect(root.scrollTop).toBe(2300);
  } finally {
    thread.unmount();
  }
});
it("拖到历史中段只取落点附近的窗口，往返命中缓存且不改写实时尾部", async () => {
  mockHistoryIntersection();
  const session = { ...info, id: "seek-window" };
  const store = useTranscript.getState();
  store.ensureView(session);
  store.mutate(session.id, (view) => {
    view.historyWindow = { beforeId: "tail", count: 4000 };
    view.blocks = [{ kind: "user", id: "tail", text: "尾部消息", atMs: 8000, images: [] }];
  });
  const offsets: number[] = [];
  vi.spyOn(rpc, "call").mockImplementation(async (_method, params) => {
    const { target } = params as { target: { kind: string; offset: number; before_id: string } };
    expect(target.kind).toBe("turns");
    expect(target.before_id).toBe("tail");
    offsets.push(target.offset);
    return {
      type: "view",
      payload: {
        kind: "turns",
        chat: {},
        entries: [
          {
            id: `q-${target.offset}`,
            at_ms: 1,
            message: { role: "User", content: [{ Text: `提问 ${target.offset}` }] },
          },
        ],
      },
    };
  });
  const thread = render(<ChatThread sessionId={session.id} />, { wrapper: TooltipProvider });
  const root = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
  if (!root) throw new Error("缺少滚动容器");
  Object.defineProperties(root, {
    clientHeight: { value: 640, configurable: true },
    scrollHeight: { value: 1100000, configurable: true },
  });
  const jump = (offset: number) =>
    fireEvent.scroll(root, { target: { scrollTop: 32 + offset * 272 } });
  try {
    jump(2000);
    await thread.findByText("提问 2000");
    jump(3600);
    await thread.findByText("提问 3600");
    expect(thread.queryByText("提问 2000")).toBeNull();
    jump(2000);
    await thread.findByText("提问 2000");
    expect(offsets.filter((n) => n === 2000)).toHaveLength(1);
    expect(offsets.some((n) => n > 2200 && n < 3400)).toBe(false);
    expect(useTranscript.getState().bySession[session.id].blocks).toHaveLength(1);
  } finally {
    thread.unmount();
    store.drop(session.id);
  }
});

it("历史刻度按已挂载的用户轮次起点定位，页内重排后无需再滚动", async () => {
  const observers = mockThreadResize();
  const outline = [0, 1, 2, 3].map((turn_offset) => ({
    turn_offset,
    entry_id: `q${turn_offset}`,
    prompt: `提问 ${turn_offset}`,
    at_ms: turn_offset + 1,
  }));
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.historyWindow = { beforeId: "tail", count: 4, outline };
    view.blocks = [{ kind: "user", id: "tail", text: "尾部消息", atMs: 5, images: [] }];
  });
  saveThreadScroll(info.id, false, {
    atBottom: false,
    offset: 0,
    viewportHeight: 640,
    measurements: [],
  });
  const entries = outline.map(({ entry_id, prompt, at_ms }) => ({
    id: entry_id,
    at_ms,
    message: { role: "User", content: [{ Text: prompt }] },
  }));
  vi.spyOn(rpc, "call").mockResolvedValue({
    type: "view",
    payload: { kind: "turns", entries, chat: {} },
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.dataset.index === "0" ? 1056 : 0;
  });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const root = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
  const first = (await thread.findByText("提问 0")).closest("[data-turn-rail-key]");
  const page = first?.parentElement;
  if (!root || !first || !page) throw new Error("缺少滚动容器或历史页");
  const tops = [0, 700, 850, 980];
  vi.spyOn(page, "offsetHeight", "get").mockReturnValue(1056);
  for (const [i, child] of Array.from(page.children).entries()) {
    vi.spyOn(child, "getBoundingClientRect").mockImplementation(
      () => new DOMRect(0, tops[i], 760, 100),
    );
  }
  const current = () =>
    thread.container
      .querySelector("[data-rail-index][aria-current]")
      ?.getAttribute("data-rail-index");
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  try {
    const resize = (target: Element) =>
      act(() => {
        observers.notify(target, []);
        vi.advanceTimersToNextFrame();
        vi.advanceTimersToNextFrame();
      });
    // 探针在页内 408px。未测量时暂按均高估算，实测后应原地修正。
    fireEvent.scroll(root, { target: { scrollTop: 352 } });
    act(() => vi.advanceTimersToNextFrame());
    expect(current()).toBe("1");
    resize(page);
    expect(current()).toBe("0");
    tops[1] = 408;
    resize(first);
    expect(current()).toBe("1");
  } finally {
    thread.unmount();
  }
});

it("折叠工作段不占消息分页，展开才读取详情，翻页越过整段", async () => {
  const intersect = mockHistoryIntersection();
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.hasMore = true;
    view.beforeEntryId = "latest";
    view.blocks = [{ kind: "user", id: "latest", text: "下一轮", atMs: 8000, images: [] }];
  });
  const change = {
    tool_call_id: "edit",
    name: "edit",
    at_ms: 2000,
    files: [{ path: "main.rs", added: 5, removed: 2 }],
    target: { kind: "entry_diff", id: "result" },
  };
  const work = {
    first_id: "start",
    last_id: "reply",
    at_ms: 1000,
    has_text: false,
    changes: [change],
  };
  const tool = { ToolCall: { id: "edit", name: "edit", arguments: '{"path":"main.rs"}' } };
  const result = { ToolResult: { tool_call_id: "edit", content: "ok", is_error: false } };
  const call = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce({
      type: "page",
      page: {
        entries: [
          { id: "reply", at_ms: 6000, message: { role: "Assistant", content: [{ Text: "回答" }] } },
        ],
        chat: { folded_work: { reply: work } },
        has_more: true,
      },
    })
    .mockResolvedValueOnce({
      type: "page",
      page: {
        entries: [
          { id: "user", at_ms: 1000, message: { role: "User", content: [{ Text: "提问" }] } },
        ],
        has_more: false,
      },
    })
    .mockResolvedValueOnce({
      type: "view",
      payload: {
        kind: "work",
        chat: {},
        entries: [{ id: "start", at_ms: 2000, message: { role: "Assistant", content: [tool] } }],
        next_offset: 1,
      },
    })
    .mockResolvedValueOnce({
      type: "view",
      payload: {
        kind: "work",
        chat: {},
        entries: [{ id: "result", at_ms: 3000, message: { role: "Tool", content: [result] } }],
        next_offset: null,
      },
    });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    await act(async () => intersect());
    await act(async () => intersect());
    expect(call).toHaveBeenCalledTimes(2);
    expect(call).toHaveBeenLastCalledWith("session/history", {
      action: "open",
      page: expect.objectContaining({ before_entry_id: "start" }),
    });
    expect(thread.getByText("提问")).toBeTruthy();
    expect(thread.getByText("回答")).toBeTruthy();
    expect(thread.queryByText("main.rs")).toBeNull();
    expect(useTranscript.getState().bySession[info.id].diffs[0].historyDetail).toEqual({
      kind: "entry_diff",
      id: "result",
    });
    const button = thread.getByRole("button", { name: /Worked 5s/ });
    expect(button.textContent).toContain("+5");
    await act(async () => {
      fireEvent.click(button);
    });
    expect(call).toHaveBeenCalledTimes(4);
    expect(call).toHaveBeenLastCalledWith("session/history", {
      action: "view",
      session_id: info.id,
      target: { kind: "work", first_id: "start", last_id: "reply", offset: 1 },
    });
    expect(thread.getByText("main.rs")).toBeTruthy();
  } finally {
    thread.unmount();
  }
});

it("百页工作流按可见区读取，拖到第 80 页无需遍历前 79 页", async () => {
  mockHistoryIntersection();
  useTranscript.getState().ensureView(info);
  const root = document.createElement("div");
  Object.defineProperties(root, {
    offsetHeight: { value: 360 },
    clientHeight: { value: 360 },
    scrollHeight: { value: 48800 },
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.hasAttribute("data-activity-index")
      ? 480
      : Number.parseInt(this.style.height, 10) || 0;
  });
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    return new DOMRect(0, this === root ? 0 : -root.scrollTop, 650, this.offsetHeight);
  });
  const offsets: number[] = [];
  vi.spyOn(rpc, "call").mockImplementation(async (_, params) => {
    const { target } = params as { target: { offset: number; end_offset: number } };
    offsets.push(target.offset);
    expect(target.end_offset).toBe(target.offset + 24);
    return { type: "view", payload: { kind: "work", entries: [], chat: {} } };
  });
  const view = render(
    <ThreadViewport.Provider
      value={{
        scroller: () => root,
        content: () => null,
        atBottom: () => false,
        adjust: () => {},
        memory: { sizes: new Map(), values: new Map() },
      }}
    >
      <HistoryWorkContent
        sessionId={info.id}
        work={{
          first_id: "first",
          last_id: "last",
          at_ms: 1,
          has_text: false,
          page_starts: Array.from({ length: 99 }, (_, i) => (i + 1) * 24),
        }}
        render={(_, offset) => <div>工作页 {offset / 24 + 1}</div>}
      />
    </ThreadViewport.Provider>,
  );
  try {
    await view.findByText("工作页 1");
    fireEvent.scroll(root, { target: { scrollTop: 79 * 488 } });
    await view.findByText("工作页 80");
    expect(offsets.length).toBeLessThan(10);
    expect(offsets).not.toContain(40 * 24);
  } finally {
    view.unmount();
  }
});

it("单轮折叠活动跨过四页时，一次触顶即可补齐提问，期间不逐页刷新 Worked", async () => {
  const intersect = mockHistoryIntersection();
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.hasMore = true;
    view.beforeEntryId = "reply";
    view.blocks = [
      { kind: "text", id: "answer", text: "原有回复" },
      { kind: "footer", id: "end", atMs: 3600000, finishReason: "Stop" },
    ];
  });
  const pages = Array.from({ length: 6 }, (_, i) => {
    const id = `call-${Math.floor(i / 2)}`;
    return {
      id: `entry-${i}`,
      at_ms: 3000000 - i * 1000,
      message:
        i % 2 === 0
          ? { role: "Tool", content: [{ ToolResult: { tool_call_id: id, content: "结果" } }] }
          : { role: "Assistant", content: [{ ToolCall: { id, name: "read", arguments: "{}" } }] },
    };
  });
  const prompt = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call");
  for (const entry of pages) {
    call.mockResolvedValueOnce({ type: "page", page: { entries: [entry], has_more: true } });
  }
  call.mockReturnValueOnce(prompt.promise);
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    const row = thread.getByText("原有回复").closest("[data-index]");
    await act(async () => intersect());
    expect(call).toHaveBeenCalledTimes(7);
    expect(thread.getByRole("status")).toBeTruthy();
    expect(thread.queryByText(/Worked/)).toBeNull();
    await act(async () => {
      prompt.resolve({
        type: "page",
        page: {
          entries: [
            { id: "user", at_ms: 0, message: { role: "User", content: [{ Text: "最初的提问" }] } },
          ],
          has_more: true,
        },
      });
    });
    expect(thread.getByText("最初的提问").closest("[data-index]")).toBe(row);
    expect(thread.getByText(/Worked 1h 0m/)).toBeTruthy();
    const { blocks, beforeEntryId } = useTranscript.getState().bySession[info.id];
    expect(beforeEntryId).toBe("user");
    expect(blocks.filter((block) => block.kind === "tool")).toMatchObject(
      [2, 1, 0].map((i) => ({ toolCallId: `call-${i}`, name: "read", result: "结果" })),
    );
    expect(call).toHaveBeenCalledTimes(7);
  } finally {
    thread.unmount();
  }
});

it("补读期间滚离顶部，保留已读页且不继续请求", async () => {
  const intersect = mockHistoryIntersection();
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.hasMore = true;
    view.beforeEntryId = "reply";
    view.blocks = [{ kind: "text", id: "answer", text: "原有回复" }];
  });
  const response = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call").mockReturnValue(response.promise);
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    await act(async () => intersect());
    await act(async () => {
      intersect(false);
      response.resolve({
        type: "page",
        page: {
          entries: [{ id: "hidden", at_ms: 2, message: { role: "Custom", content: [] } }],
          has_more: true,
        },
      });
    });
    expect(call).toHaveBeenCalledTimes(1);
    expect(useTranscript.getState().bySession[info.id]).toMatchObject({
      beforeEntryId: "hidden",
      loadingOlder: false,
      hasMore: true,
    });
  } finally {
    thread.unmount();
  }
});

it("顶部仍可见时随游标补读折叠页，加载中去重，失败后只手动重试", async () => {
  const intersect = mockHistoryIntersection();
  const store = useTranscript.getState();
  store.ensureView(info);
  store.mutate(info.id, (view) => {
    view.hasMore = true;
    view.beforeEntryId = "reply";
    view.blocks = [
      { kind: "text", id: "answer", text: "原有回复" },
      { kind: "footer", id: "end", atMs: 3, finishReason: "Stop" },
    ];
  });
  const response = Promise.withResolvers<unknown>();
  const call = vi
    .spyOn(rpc, "call")
    .mockReturnValueOnce(response.promise)
    .mockRejectedValueOnce(new Error("读取失败"))
    .mockResolvedValueOnce({
      type: "page",
      page: {
        entries: [{ id: "user", at_ms: 1, message: { role: "User", content: [{ Text: "提问" }] } }],
        has_more: false,
      },
    });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    await act(async () => {
      intersect();
      intersect();
    });
    expect(call).toHaveBeenCalledTimes(1);
    expect(thread.getByRole("status").querySelector(".animate-spin")).toBeTruthy();
    await act(async () => {
      response.resolve({
        type: "page",
        page: {
          entries: [{ id: "hidden", at_ms: 2, message: { role: "Custom", content: [] } }],
          has_more: true,
        },
      });
    });
    await act(async () => intersect());
    expect(call).toHaveBeenLastCalledWith("session/history", {
      action: "open",
      page: expect.objectContaining({ before_entry_id: "hidden" }),
    });
    await act(async () => intersect());
    expect(call).toHaveBeenCalledTimes(2);
    await act(async () => {
      fireEvent.click(thread.getByRole("button", { name: /Retry/i }));
    });
    expect(call).toHaveBeenCalledTimes(3);
    expect(call).toHaveBeenLastCalledWith("session/history", {
      action: "open",
      page: expect.objectContaining({ before_entry_id: "hidden" }),
    });
    expect(thread.getByText("提问")).toBeTruthy();
    expect(thread.queryByRole("status")).toBeNull();
    expect(thread.queryByRole("button", { name: /load older|retry/i })).toBeNull();
  } finally {
    thread.unmount();
  }
});

it("复制回复按需拼接全部正文，保留空段、顺序和流式入口", async () => {
  // jsdom 不做布局；只补观察器接口，使用真实对话、轮次订阅与复制按钮。
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  for (const texts of [["前段\n中文", "尾段\n\n"], ["", ""], ["", "尾段"], [""], []]) {
    const expected = texts.join("\n\n");
    const view = createView(info);
    view.blocks = [
      ...texts.map((text, index) => ({ kind: "text" as const, id: `t${index}`, text })),
      { kind: "footer", id: "footer", atMs: 1, finishReason: "Stop" },
    ];
    useTranscript.setState({ bySession: { [info.id]: view } });
    const join = Array.prototype.join;
    let replyJoins = 0;
    const spy = vi.spyOn(Array.prototype, "join").mockImplementation(function (
      this: unknown[],
      separator,
    ) {
      if (
        separator === "\n\n" &&
        this.length === texts.length &&
        this.every((text, index) => text === texts[index])
      ) {
        replyJoins++;
      }
      return join.call(this, separator);
    });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    expect(replyJoins).toBe(0);
    const button = thread.queryByRole("button", { name: "Copy reply" });
    expect(Boolean(button)).toBe(Boolean(expected));
    if (button) {
      const footerBar = button.parentElement;
      expect(footerBar?.classList.contains("opacity-0")).toBe(true);
      expect(footerBar?.classList.contains("opacity-100")).toBe(false);
      expect(footerBar?.classList.contains("group-hover/assistant:opacity-100")).toBe(true);
      fireEvent.click(button);
      expect(writeText).toHaveBeenLastCalledWith(expected);
      expect(replyJoins).toBe(1);
    }
    act(() =>
      useTranscript.getState().mutate(info.id, (draft) => {
        draft.running = true;
      }),
    );
    expect(thread.queryByRole("button", { name: "Copy reply" })).toBeNull();
    act(() =>
      useTranscript.getState().mutate(info.id, (draft) => {
        draft.running = false;
      }),
    );
    expect(Boolean(thread.queryByRole("button", { name: "Copy reply" }))).toBe(Boolean(expected));
    thread.unmount();
    spy.mockRestore();
  }
});

it.each([false, true])("子代理结果随工作流折叠并响应工具档位（正文后返回：%s）", async (late) => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const meta = { agent_id: "child", title: "探查者", status: "completed" as const };
  const body = `第一段\n\n${"中间段\n\n".repeat(BRIEF_BODY_ROWS)}报告末尾`;
  for (const restored of [false, true]) {
    usePrefs.setState({ toolDetail: "brief", workCollapse: "all" });
    const view = createView(info);
    view.running = true;
    view.blocks = [{ kind: "reasoning", id: "thinking", text: "已折叠的处理过程" }];
    if (restored) {
      view.blocks.push(
        ...entriesToBlocks([
          {
            id: "result",
            at_ms: 1,
            message: { role: "Custom", content: [{ Text: body }] },
            agent_result: meta,
          },
        ]),
      );
    } else {
      applyUpdate(view, { type: "agent_result", entry_id: "result", at_ms: 1, meta, body });
    }
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    expect(thread.getByText("第一段")).toBeTruthy();
    expect(thread.queryByText("报告末尾")).toBeNull();
    act(() =>
      useTranscript.getState().mutate(info.id, (draft) => {
        draft.running = false;
        draft.blocks.splice(late ? 1 : draft.blocks.length, 0, {
          kind: "text",
          id: "reply",
          text: "父代理回复",
        });
        draft.blocks.push({ kind: "footer", id: "footer", atMs: 2, finishReason: "Stop" });
      }),
    );
    await waitFor(() => {
      expect(thread.getByText("父代理回复")).toBeTruthy();
      expect(thread.queryByText("已折叠的处理过程")).toBeNull();
      expect(thread.queryByRole("button", { name: /Subagent result 探查者/ })).toBeNull();
      expect(thread.queryByText("第一段")).toBeNull();
    });
    // 正文后又收到结果时，两段工作独立收起，正文留在原位。
    if (late) {
      const folds = thread.getAllByRole("button", { name: "Process" });
      expect(folds).toHaveLength(2);
      expect(thread.queryByRole("button", { name: /Worked/ })).toBeNull();
      fireEvent.click(folds[1]);
    } else {
      fireEvent.click(thread.getByRole("button", { name: /Worked/ }));
    }
    expect(thread.getByText("父代理回复")).toBeTruthy();
    expect(thread.getByText("第一段")).toBeTruthy();
    const header = thread.getByRole("button", { name: /Subagent result 探查者/ });
    fireEvent.click(header);
    expect(thread.getByText("报告末尾")).toBeTruthy();
    act(() => usePrefs.setState({ toolDetail: "hidden" }));
    expect(thread.getByRole("button", { name: /Subagent result 探查者/ })).toBeTruthy();
    expect(thread.queryByText("第一段")).toBeNull();
    act(() => usePrefs.setState({ toolDetail: "brief" }));
    expect(thread.getByText("第一段")).toBeTruthy();
    expect(thread.queryByText("报告末尾")).toBeNull();
    // 直接点击子代理标题本身应进入 Full View（不再依赖行尾 Open 按钮）。
    fireEvent.click(thread.getByRole("button", { name: "探查者" }));
    expect(useUi.getState().focusedAgents[info.id]).toEqual(["child"]);
    useUi.setState({ focusedAgents: {} });
    thread.unmount();
    // 实时和回放是两份独立样例，不能让上一份手动展开的 Worked 影响下一份。
    useTranscript.getState().drop(info.id);
  }
});

it("最新轮次分段折叠工作并常显模型消息，下一条用户消息才合并工作段", () => {
  usePrefs.setState({ workCollapse: "previous" });
  mockThreadResize();
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u1", text: "检查", atMs: 0, images: [] },
    { kind: "reasoning", id: "r1", text: "检查依赖" },
    { kind: "text", id: "progress", text: "开始构建", startMs: 1000, endMs: 2000 },
    { kind: "reasoning", id: "r2", text: "检查构建结果" },
  ];
  view.running = true;
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const mutate = (run: (current: typeof view) => void) =>
    act(() => useTranscript.getState().mutate(info.id, run));
  expect(thread.getByRole("button", { name: "Worked 1s", expanded: false })).toBeTruthy();
  expect(thread.getByRole("button", { name: /^Working/, expanded: true })).toBeTruthy();
  mutate((current) => {
    current.running = false;
    current.blocks.push(
      { kind: "text", id: "answer", text: "构建成功", startMs: 4000 },
      { kind: "footer", id: "f1", atMs: 5000, finishReason: "Stop" },
    );
  });
  const first = thread.getByRole("button", { name: "Worked 1s", expanded: false });
  const last = thread.getByRole("button", { name: "Worked 2s", expanded: false });
  expect(thread.getAllByRole("button", { name: /^Worked/ })).toHaveLength(2);
  expect(thread.getByText("开始构建")).toBeTruthy();
  expect(thread.getByText("构建成功")).toBeTruthy();
  expect(thread.queryByText("检查依赖")).toBeNull();
  expect(thread.queryByText("检查构建结果")).toBeNull();
  fireEvent.click(first);
  expect(thread.getByText("检查依赖")).toBeTruthy();
  expect(last.getAttribute("aria-expanded")).toBe("false");
  expect(thread.queryByText("检查构建结果")).toBeNull();
  fireEvent.click(first);
  thread.rerender(<ChatThread sessionId="other" />);
  thread.rerender(<ChatThread sessionId={info.id} />);
  expect(thread.getAllByRole("button", { name: /^Worked/, expanded: false })).toHaveLength(2);
  expect(thread.getByText("开始构建")).toBeTruthy();
  mutate((current) => {
    current.blocks.push(
      { kind: "note", id: "n", command: "/session", tone: "info", text: "会话信息", atMs: 5100 },
      { kind: "bash", id: "b", command: "pwd", output: "/tmp", atMs: 5200 },
    );
  });
  expect(thread.getByRole("button", { name: "Worked 2s", expanded: false })).toBeTruthy();
  expect(thread.getByText("开始构建")).toBeTruthy();
  mutate((current) => {
    current.blocks.push({ kind: "user", id: "u2", text: "测试", images: [], atMs: 6000 });
  });
  const previous = thread.getByRole("button", { name: "Worked 4s", expanded: false });
  expect(thread.queryByText("开始构建")).toBeNull();
  expect(thread.getByText("构建成功")).toBeTruthy();
  mutate((current) => {
    current.blocks.push(
      { kind: "reasoning", id: "r3", text: "运行测试" },
      { kind: "footer", id: "f2", atMs: 9000, finishReason: "Stop" },
    );
  });
  const second = thread.getByRole("button", { name: "Worked 3s", expanded: false });
  act(() => usePrefs.setState({ workCollapse: "never" }));
  expect(thread.getAllByRole("button", { name: /^Worked/, expanded: true })).toHaveLength(4);
  fireEvent.click(second);
  expect(second.getAttribute("aria-expanded")).toBe("false");
  fireEvent.click(second);
  expect(second.getAttribute("aria-expanded")).toBe("true");
  act(() => usePrefs.setState({ workCollapse: "all" }));
  expect(previous.getAttribute("aria-expanded")).toBe("false");
  expect(second.getAttribute("aria-expanded")).toBe("false");
  thread.unmount();
});

it.each([false, true])("恢复最新轮次后按段折叠工作并显示中间正文（分页：%s）", async (paged) => {
  usePrefs.setState({ workCollapse: "previous" });
  mockThreadResize();
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(1200);
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(1200);
  useTranscript.getState().ensureView(info);
  const entries: TranscriptEntry[] = [
    {
      id: "work-1",
      at_ms: 1000,
      message: { role: "Assistant", content: [{ Reasoning: { Text: { text: "检查依赖" } } }] },
    },
    {
      id: "progress",
      at_ms: 2000,
      message: { role: "Assistant", content: [{ Text: "开始构建" }] },
      response: { model: "m", text_spans: [{ start_ms: 1000, end_ms: 2000 }] },
    },
    {
      id: "work-2",
      at_ms: 3000,
      message: { role: "Assistant", content: [{ Reasoning: { Text: { text: "检查构建结果" } } }] },
    },
  ];
  const call = vi.spyOn(rpc, "call").mockImplementation(async (_, params) => {
    const { target } = params as { target: { offset: number; end_offset?: number } };
    return {
      type: "view",
      payload: {
        kind: "work",
        entries: entries.slice(target.offset, target.end_offset),
        chat: {},
      },
    };
  });
  const view = createView(info);
  view.blocks = entriesToBlocks(
    [
      { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "检查" }] } },
      {
        id: "answer",
        at_ms: 5000,
        message: { role: "Assistant", content: [{ Text: "构建成功" }] },
        finish_reason: "Stop",
        response: { model: "m", text_spans: [{ start_ms: 4000, end_ms: 5000 }] },
      },
    ],
    [],
    "history:",
    {
      folded_work: {
        answer: {
          first_id: "work-1",
          last_id: "answer",
          at_ms: 1000,
          has_text: true,
          ...(paged ? { page_starts: [2] } : {}),
        },
      },
    },
  );
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  await thread.findByText("开始构建");
  await waitFor(() => {
    expect(thread.getAllByRole("button", { name: /^Worked/, expanded: false })).toHaveLength(2);
  });
  expect(thread.getByText("构建成功")).toBeTruthy();
  expect(thread.queryByText("检查依赖")).toBeNull();
  expect(thread.queryByText("检查构建结果")).toBeNull();
  expect(call).toHaveBeenCalledTimes(paged ? 2 : 1);
  const folds = thread.getAllByRole("button", { name: /^Worked/ });
  fireEvent.click(folds[1]);
  expect(thread.getByText("检查构建结果")).toBeTruthy();
  expect(thread.queryByText("检查依赖")).toBeNull();
  expect(thread.getByText("开始构建")).toBeTruthy();
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      current.blocks.push({ kind: "user", id: "next", text: "测试", images: [], atMs: 6000 });
    }),
  );
  expect(thread.queryByText("开始构建")).toBeNull();
  expect(thread.getByText("构建成功")).toBeTruthy();
  expect(thread.getAllByRole("button", { name: /^Worked/, expanded: false })).toHaveLength(1);
  thread.unmount();
});

it("手动收起 Worked 后续跑，Working 无需切换会话就能展开", () => {
  usePrefs.setState({ workCollapse: "never" });
  mockThreadResize();
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u", text: "检查", atMs: 0, images: [] },
    { kind: "reasoning", id: "r", text: "检查依赖" },
    { kind: "footer", id: "f", atMs: 2000, finishReason: "Interrupted" },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const header = thread.getByRole("button", { name: "Worked 2s", expanded: true });
  fireEvent.click(header);
  expect(header.getAttribute("aria-expanded")).toBe("false");

  const mutate = (run: (current: typeof view) => void) =>
    act(() => useTranscript.getState().mutate(info.id, run));
  mutate((current) => {
    current.running = true;
    current.blocks.push({ kind: "reasoning", id: "more", text: "检查构建结果" });
  });
  expect(thread.getByRole("button", { name: /^Working/, expanded: true })).toBe(header);
  thread.rerender(<ChatThread sessionId="other" />);
  thread.rerender(<ChatThread sessionId={info.id} />);
  expect(thread.getByRole("button", { name: /^Working/, expanded: true })).toBeTruthy();

  // 再次收尾时恢复之前对 Worked 的选择。
  mutate((current) => {
    current.running = false;
    current.blocks.push({ kind: "footer", id: "done", atMs: 4000, finishReason: "Stop" });
  });
  expect(thread.getByRole("button", { name: "Worked 4s", expanded: false })).toBeTruthy();
  thread.unmount();
});

it("正文把过程切成「工作了」段，完成后整体再折叠一层", async () => {
  usePrefs.setState({ workCollapse: "all" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useI18n.setState({ locale: "zh" });
  const call = (id: string, command: string) => ({
    ToolCall: { id, name: "bash", arguments: JSON.stringify({ command }) },
  });
  const result = (id: string, at_ms: number) => ({
    id: `${id}-result`,
    at_ms,
    message: {
      role: "Tool" as const,
      content: [{ ToolResult: { tool_call_id: id, content: "ok", is_error: false } }],
    },
  });
  const entries = [
    { id: "user", at_ms: 0, message: { role: "User" as const, content: [{ Text: "问题" }] } },
    {
      id: "a1",
      at_ms: 1000,
      message: { role: "Assistant" as const, content: [call("c1", "printf ONE")] },
    },
    result("c1", 2000),
    {
      id: "a2",
      at_ms: 6500,
      message: {
        role: "Assistant" as const,
        content: [{ Text: "中途说明" }, call("c2", "printf TWO")],
      },
      response: { model: "test/gpt-test", text_spans: [{ start_ms: 5000, end_ms: 6000 }] },
    },
    result("c2", 8000),
    {
      id: "a3",
      at_ms: 10_000,
      message: { role: "Assistant" as const, content: [{ Text: "最终回复" }] },
      response: { model: "test/gpt-test", text_spans: [{ start_ms: 9000, end_ms: 9500 }] },
    },
  ];
  for (const running of [true, false]) {
    const view = createView(info);
    view.blocks = entriesToBlocks(running ? entries.slice(0, -1) : entries);
    view.running = running;
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    if (running) {
      expect(thread.getByRole("button", { name: "Worked 5s" })).toBeTruthy();
      expect(thread.queryByRole("button", { name: /printf ONE/ })).toBeNull();
      expect(thread.getByText("中途说明")).toBeTruthy();
      expect(thread.getByRole("button", { name: /^Ran printf TWO/, expanded: true })).toBeTruthy();
      expect(thread.getByRole("button", { name: /^Bash printf TWO$/ })).toBeTruthy();
    } else {
      expect(thread.queryByText("中途说明")).toBeNull();
      expect(thread.getByText("最终回复")).toBeTruthy();
      expect(thread.getByText("gpt-test")).toBeTruthy();
      fireEvent.click(thread.getByRole("button", { name: "Worked 9s" }));
      expect(thread.getByText("中途说明")).toBeTruthy();
      expect(thread.queryByRole("button", { name: /printf/ })).toBeNull();
      fireEvent.click(thread.getByRole("button", { name: "Worked 3s" }));
      expect(thread.getByRole("button", { name: /printf TWO/ })).toBeTruthy();
      expect(thread.getByRole("button", { name: "Worked 5s" })).toBeTruthy();
    }
    thread.unmount();
  }

  // 最终回复之后存在常显告警时，不产生空工作段导致外层内再套一层折叠。
  const withTrailingNotice = createView(info);
  withTrailingNotice.blocks = [
    ...entriesToBlocks([entries[0], entries[1], entries[2], entries[5]]),
    { kind: "status", id: "warn-1", tone: "warn", text: "末尾告警" },
  ];
  withTrailingNotice.running = false;
  useTranscript.setState({ bySession: { [info.id]: withTrailingNotice } });
  const trailing = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(trailing.getByText("末尾告警")).toBeTruthy();
  fireEvent.click(trailing.getByRole("button", { name: "Worked 9s" }));
  expect(trailing.getByRole("button", { name: /printf ONE/ })).toBeTruthy();
  expect(trailing.getAllByRole("button", { name: /Worked/ })).toHaveLength(1);
  trailing.unmount();
});

it("等待和异常收尾保留中间正文，续跑正常交付后才合并工作段", async () => {
  usePrefs.setState({ workCollapse: "all" });
  mockThreadResize();
  const view = createView(info);
  view.blocks = entriesToBlocks([
    { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "检查任务" }] } },
    {
      id: "a",
      at_ms: 2000,
      message: {
        role: "Assistant",
        content: [
          { Text: "正在等候消息" },
          { ToolCall: { id: "w", name: "swarm_wait", arguments: "{}" } },
        ],
      },
      response: { model: "m", text_spans: [{ start_ms: 1000, end_ms: 2000 }] },
    },
    {
      id: "t",
      at_ms: 3000,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "w", content: "{}", is_error: false } }],
      },
      finish_reason: "Stop",
    },
  ]);
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  await act(async () => {});
  expect(thread.getByText("正在等候消息")).toBeTruthy();
  expect(thread.getByRole("button", { name: "Worked 1s" }).getAttribute("aria-expanded")).toBe(
    "false",
  );
  const reasons = ["Interrupted", "Length", { Other: "error" }, { Other: "suspended" }] as const;
  for (const finish of reasons) {
    act(() =>
      useTranscript.getState().mutate(info.id, (current) => {
        current.blocks = [
          ...view.blocks,
          { kind: "text", id: "partial", text: "未写完的回复", startMs: 4000 },
          { kind: "footer", id: "incomplete", finishReason: finish, atMs: 5000 },
        ];
      }),
    );
    expect(thread.getByText("正在等候消息")).toBeTruthy();
    expect(thread.getByText("未写完的回复")).toBeTruthy();
    expect(thread.getByRole("button", { name: "Retry" })).toBeTruthy();
  }
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      current.blocks.push(
        { kind: "text", id: "final", text: "任务已完成", startMs: 6000 },
        { kind: "footer", id: "done", finishReason: "Stop", atMs: 7000 },
      );
    }),
  );
  expect(thread.getByText("任务已完成")).toBeTruthy();
  expect(thread.queryByText("正在等候消息")).toBeNull();
  expect(thread.queryByText("未写完的回复")).toBeNull();
  expect(thread.getByRole("button", { name: "Worked 6s" })).toBeTruthy();
  thread.unmount();
});

it("用户多行消息按显式换行拆分为独立行块，保留空行与引用控件并收敛末尾单换行", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [
    {
      kind: "user",
      id: "multi",
      text: "第一行 #1\n第二行\n\n空行后第三行\n",
      images: [{ Base64: { media_type: "image/png", data: "AA==" } }],
      atMs: 0,
    },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});

  const rows = [...thread.container.querySelectorAll(".moc-text-line")];
  expect(rows).toHaveLength(4);
  expect(rows[0].textContent).toContain("第一行");
  expect(rows[0].textContent).toContain("#1");
  expect(rows[1].textContent).toBe("第二行");
  expect(rows[2].classList.contains("moc-text-line-empty")).toBe(true);
  expect(rows[2].querySelector("br")).not.toBeNull();
  expect(rows[3].textContent).toBe("空行后第三行");
  expect(thread.getByRole("button", { name: "Comment" })).toBeTruthy();
  expect(thread.getByRole("button", { name: "Annotate" })).toBeTruthy();
  act(() =>
    useTranscript.getState().mutate(info.id, (session) => {
      session.readOnly = true;
    }),
  );
  expect(thread.queryByRole("button", { name: "Comment" })).toBeNull();
  expect(thread.queryByRole("button", { name: "Annotate" })).toBeNull();
  fireEvent.click(rows[0].querySelector("button") as HTMLButtonElement);
  expect(thread.getByRole("dialog").querySelector("img")?.getAttribute("src")).toBe(
    "data:image/png;base64,AA==",
  );
  expect(thread.queryByRole("button", { name: "Annotate" })).toBeNull();
  thread.unmount();
});

it("widgets 偏好关闭后主对话不再渲染交互组件卡片", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "q", text: "画一个计数器", images: [], atMs: 0 },
    { kind: "text", id: "a", text: '```widget title="计数器"\n<div>0</div>\n```' },
    { kind: "footer", id: "f", finishReason: "Stop", atMs: 1 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );

  await waitFor(() => {
    expect(thread.container.querySelector("iframe")).not.toBeNull();
  });

  act(() => usePrefs.setState({ widgets: false }));
  await waitFor(() => {
    expect(thread.container.querySelector("iframe")).toBeNull();
    expect(thread.container.querySelector('[data-streamdown="code-block"]')).not.toBeNull();
  });
  thread.unmount();
});

it("进行中活跃段默认展开并展示实时动态标题，可点标题折叠与展开，收尾后保留 Worked 标题", async () => {
  usePrefs.setState({ workCollapse: "all" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [{ kind: "user", id: "q", text: "检查代码", images: [], atMs: 1000 }];
  applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 1000 }, 1000);
  applyUpdate(
    view,
    {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "reasoning", delta: "**Preparing prefix tests**\nChecking layout" },
    },
    1500,
  );
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});

  // 初始默认展开，顶部动态标题显示思考小标题。
  const header = thread.getByRole("button", { name: /Preparing prefix tests/ });
  expect(header.getAttribute("aria-expanded")).toBe("true");
  expect(thread.getByText("Thinking")).toBeTruthy();

  // 执行工具后顶部标题实时切到工具描述/目标，且保持展开。
  await act(async () => {
    useTranscript.getState().mutate(info.id, (current) => {
      applyUpdate(
        current,
        {
          type: "tool_started",
          prompt_id: "p",
          tool_call_id: "c1",
          name: "bash",
          arguments: JSON.stringify({
            description: "Run cargo check",
            command: "cargo check --workspace",
          }),
        },
        3000,
      );
    });
  });
  await waitFor(() => {
    expect(thread.getByRole("button", { name: /^Run cargo check/ })).toBeTruthy();
  });
  expect(thread.getByRole("button", { name: /Bash Run cargo check/ })).toBeTruthy();

  // 点击动态标题可收起当前活动列表，再点击重新展开。
  fireEvent.click(thread.getByRole("button", { name: /^Run cargo check/ }));
  expect(
    thread.getByRole("button", { name: /^Run cargo check/ }).getAttribute("aria-expanded"),
  ).toBe("false");
  await waitFor(() => {
    expect(thread.queryByRole("button", { name: /Bash Run cargo check/ })).toBeNull();
  });

  fireEvent.click(thread.getByRole("button", { name: /^Run cargo check/ }));
  await waitFor(() => {
    expect(thread.getByRole("button", { name: /Bash Run cargo check/ })).toBeTruthy();
  });
  const liveFoldButton = thread.getByRole("button", { name: /^Run cargo check/ });

  // 轮次结束后保持同一 WorkFold 按钮实例原位平滑收拢并切回 Worked 标题。
  await act(async () => {
    useTranscript.getState().mutate(info.id, (current) => {
      applyUpdate(
        current,
        {
          type: "tool_finished",
          prompt_id: "p",
          tool_call_id: "c1",
          name: "bash",
          arguments: JSON.stringify({
            description: "Run cargo check",
            command: "cargo check --workspace",
          }),
          status: "completed",
          result: { tool_call_id: "c1", content: "ok", is_error: false, images: [] },
          duration_ms: 500,
        },
        3500,
      );
      applyUpdate(
        current,
        {
          type: "prompt_finished",
          prompt_id: "p",
          message: { role: "Assistant", content: [{ Text: "检查完成" }] },
          finish_reason: "Stop",
          usage: { input_tokens: 1, output_tokens: 1 },
        },
        6000,
      );
    });
  });
  await waitFor(() => {
    const workedButton = thread.getByRole("button", { name: /Worked 5s/ });
    expect(workedButton).toBe(liveFoldButton);
    expect(workedButton.getAttribute("aria-expanded")).toBe("false");
    expect(thread.getByText("检查完成")).toBeTruthy();
  });
  thread.unmount();
});

it("子代理会话把首条父任务渲染为无框 Task 引导线块，后续父代理消息仍折叠为 Message from Parent Agent", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const childInfo: SessionInfo = {
    ...info,
    id: "child-session",
    parent_session_id: "parent-session",
  };
  const view = createView(childInfo);
  view.blocks = [
    { kind: "user", id: "u1", text: "父代理派发的初始长任务", images: [], atMs: 1 },
    { kind: "text", id: "t1", text: "收到，开始排查" },
    {
      kind: "agent-message",
      id: "m1",
      fromId: "parent-session",
      from: "主会话",
      delivery: "injected",
      body: "补充检查边界条件",
      atMs: 2,
    },
    { kind: "user", id: "u2", text: "人类用户直接追问", images: [], atMs: 3 },
  ];
  useTranscript.setState({ bySession: { [childInfo.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={childInfo.id} compact />
    </TooltipProvider>,
  );
  await act(async () => {});

  // 首条父任务以 Task 左引导线块直接展示，后续父代理消息默认收起，人类直接插话可见。
  expect(thread.getByText("Task")).toBeTruthy();
  expect(thread.getByText("父代理派发的初始长任务")).toBeTruthy();
  expect(thread.queryByText("补充检查边界条件")).toBeNull();
  expect(thread.getByText("人类用户直接追问")).toBeTruthy();

  expect(thread.getByText("收到，开始排查")).toBeTruthy();
  expect(thread.queryByRole("button", { name: /Worked/ })).toBeNull();
  fireEvent.click(thread.getByRole("button", { name: /Process/ }));
  fireEvent.click(thread.getByRole("button", { name: /Message from Parent Agent/ }));
  expect(thread.getByText("补充检查边界条件")).toBeTruthy();
  thread.unmount();
});

it("子代理成功交付的 yield 卡片直接呈现在 Worked 之外的正文位置，失败 yield 仍留在过程折叠", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  usePrefs.setState({ toolDetail: "hidden" });
  const childInfo: SessionInfo = {
    ...info,
    id: "child-yield-session",
    parent_session_id: "parent-session",
  };
  const report = [
    "## 调研结论",
    "",
    "- 第 1 项检查通过",
    "- 第 2 项检查通过",
    "- 第 3 项检查通过",
    "- 第 4 项检查通过",
    "- 第 5 项检查通过",
    "- 完整报告尾部验证标记",
  ].join("\n");
  const view = createView(childInfo);
  view.blocks = entriesToBlocks([
    { id: "u1", at_ms: 0, message: { role: "User", content: [{ Text: "排查渲染问题" }] } },
    {
      id: "a1",
      at_ms: 1000,
      message: {
        role: "Assistant",
        content: [
          { ToolCall: { id: "c-read", name: "read", arguments: '{"path":"src/app.tsx"}' } },
        ],
      },
    },
    {
      id: "t1",
      at_ms: 1500,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "c-read", content: "ok", is_error: false } }],
      },
    },
    {
      id: "a2",
      at_ms: 2500,
      message: {
        role: "Assistant",
        content: [
          { Text: "即将提交最终报告" },
          { ToolCall: { id: "c-y-err", name: "yield", arguments: '{"report":"缺字段"}' } },
        ],
      },
      response: { model: "test/gpt-test", text_spans: [{ start_ms: 2000, end_ms: 2400 }] },
    },
    {
      id: "t2",
      at_ms: 2600,
      message: {
        role: "Tool",
        content: [
          {
            ToolResult: {
              tool_call_id: "c-y-err",
              content: "yield requires result",
              is_error: true,
            },
          },
        ],
      },
    },
    {
      id: "a3",
      at_ms: 4000,
      message: {
        role: "Assistant",
        content: [
          {
            ToolCall: {
              id: "c-y-ok",
              name: "yield",
              arguments: JSON.stringify({ report, result: { status: "done", count: 5 } }),
            },
          },
        ],
      },
    },
    {
      id: "t3",
      at_ms: 4100,
      finish_reason: "Stop",
      message: {
        role: "Tool",
        content: [
          {
            ToolResult: {
              tool_call_id: "c-y-ok",
              content: "Final report delivered to the parent agent; this turn ends now.",
              is_error: false,
            },
          },
        ],
      },
    },
    // 纯 yield 轮次：无前置过程时不出现空 Worked 折叠行。
    { id: "u2", at_ms: 5000, message: { role: "User", content: [{ Text: "直接汇报" }] } },
    {
      id: "a4",
      at_ms: 6000,
      message: {
        role: "Assistant",
        content: [
          { ToolCall: { id: "c-y-pure", name: "yield", arguments: '{"report":"极简直出报告"}' } },
        ],
      },
    },
    {
      id: "t4",
      at_ms: 6100,
      finish_reason: "Stop",
      message: {
        role: "Tool",
        content: [
          {
            ToolResult: {
              tool_call_id: "c-y-pure",
              content: "Final report delivered to the parent agent; this turn ends now.",
              is_error: false,
            },
          },
        ],
      },
    },
  ]);
  useTranscript.setState({ bySession: { [childInfo.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={childInfo.id} />
    </TooltipProvider>,
  );
  await act(async () => {});

  // 即使全局工具档位为 hidden，成功交付的 yield 块仍以无框左引导线样式完整展现在正文位置，且只有第一轮有 Worked。
  expect(thread.getAllByRole("button", { name: /^Worked / })).toHaveLength(1);
  const yieldCard = thread.container.querySelector("[data-yield-card]");
  expect(yieldCard?.className).toContain("border-l-2");
  expect(yieldCard?.className).not.toContain("bg-code");
  expect(yieldCard?.className).not.toContain("ring-border-subtle");
  expect(thread.getByText("调研结论")).toBeTruthy();
  expect(thread.getByText("完整报告尾部验证标记")).toBeTruthy();
  expect(thread.getByText("极简直出报告")).toBeTruthy();
  expect(thread.queryByText("即将提交最终报告")).toBeNull();
  expect(thread.queryByText("src/app.tsx")).toBeNull();

  // 结构化 result 默认收起，点击可展开查看 JSON。
  expect(thread.queryByText(/"count": 5/)).toBeNull();
  fireEvent.click(thread.getByRole("button", { name: "Structured result" }));
  expect(thread.getByText(/"count": 5/)).toBeTruthy();

  // 卡片顶栏支持收起为单行摘要并重新展开。
  const yieldToggle = thread.getAllByRole("button", { name: /^Yield/ })[0];
  fireEvent.click(yieldToggle);
  await waitFor(() => expect(thread.queryByText("完整报告尾部验证标记")).toBeNull());
  expect(thread.getByText("调研结论")).toBeTruthy();
  fireEvent.click(yieldToggle);
  expect(thread.getByText("完整报告尾部验证标记")).toBeTruthy();

  // 展开 Worked 只包含过程工具、过渡文本与失败的 yield，不重复展示已提升的成功 yield。
  fireEvent.click(thread.getByRole("button", { name: /^Worked / }));
  expect(thread.getByText("即将提交最终报告")).toBeTruthy();
  const innerFolds = thread.getAllByRole("button", { name: /^Worked / });
  fireEvent.click(innerFolds[2]);
  expect(thread.getAllByRole("button", { name: /Yield Final report/ })).toHaveLength(1);
  thread.unmount();
});

it("回退对话默认弹二次确认，但最后一条仅遇上游错误的消息免确认直接回退", async () => {
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const rewindSpy = vi.spyOn(lifecycle, "rewind").mockResolvedValue(undefined);
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u1", entryId: "entry-1", text: "第一条提问", images: [], atMs: 1 },
    { kind: "text", id: "t1", text: "第一条回复" },
    { kind: "footer", id: "f1", finishReason: "Stop", atMs: 2 },
    { kind: "user", id: "u2", entryId: "entry-2", text: "第二条失败提问", images: [], atMs: 3 },
    { kind: "status", id: "s2", tone: "error", text: "Upstream 502 Bad Gateway" },
    { kind: "footer", id: "f2", finishReason: { Other: "error" }, atMs: 4 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});

  const editButtons = thread.getAllByRole("button", { name: "Rewind chat & edit" });
  expect(editButtons).toHaveLength(2);

  // 非最后一条消息：先弹二次确认；取消不触发 rewind，确认后才执行。
  fireEvent.click(editButtons[0]);
  expect(rewindSpy).not.toHaveBeenCalled();
  expect(thread.getByRole("alertdialog")).toBeTruthy();
  fireEvent.click(thread.getByRole("button", { name: "Cancel" }));
  expect(rewindSpy).not.toHaveBeenCalled();

  fireEvent.click(editButtons[0]);
  fireEvent.click(thread.getByRole("button", { name: "Rewind chat" }));
  await waitFor(() => expect(rewindSpy).toHaveBeenCalledWith(info.id, "entry-1", "第一条提问"));

  // 最后一条消息（其后仅有上游错误提示与空错误尾注）：免确认直接触发 rewind。
  rewindSpy.mockClear();
  fireEvent.click(editButtons[1]);
  expect(thread.queryByRole("alertdialog")).toBeNull();
  await waitFor(() => expect(rewindSpy).toHaveBeenCalledWith(info.id, "entry-2", "第二条失败提问"));
  thread.unmount();
});

it("用户气泡与助手回复均提供无确认分叉按钮，只读会话允许分叉，运行中与子代理隐藏分叉", async () => {
  useI18n.setState({ locale: "en" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const forkSpy = vi
    .spyOn(lifecycle, "forkSession")
    .mockResolvedValue({ ...info, id: "forked-id", forked_from: info.id });

  // 1) 只读顶层会话：Rewind 隐藏，但用户 Fork & edit 与助手 Fork from here 均可用且免确认。
  const readOnlyView = createView(info);
  readOnlyView.readOnly = true;
  readOnlyView.blocks = [
    { kind: "user", id: "u1", entryId: "entry-u1", text: "第一问", images: [], atMs: 1 },
    { kind: "text", id: "t1", entryId: "entry-a1", text: "第一答" },
    { kind: "footer", id: "f1", entryId: "entry-a1", finishReason: "Stop", atMs: 2 },
  ];
  useTranscript.setState({ bySession: { [info.id]: readOnlyView } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(thread.queryByRole("button", { name: "Rewind chat & edit" })).toBeNull();
  await act(async () => {
    fireEvent.click(thread.getByRole("button", { name: "Fork & edit" }));
  });
  await waitFor(() => expect(forkSpy).toHaveBeenCalledWith(info.id, { entryId: "entry-u1" }));
  const forkFromHere = thread.getByRole("button", { name: "Fork from here" }) as HTMLButtonElement;
  await waitFor(() => expect(forkFromHere.disabled).toBe(false));
  forkSpy.mockClear();
  fireEvent.click(forkFromHere);
  await waitFor(() => expect(forkSpy).toHaveBeenCalledWith(info.id, { entryId: "entry-a1" }));
  thread.unmount();

  // 2) 运行中或子代理会话：隐藏全部消息级分叉按钮。
  const childInfo: SessionInfo = { ...info, id: "child-1", parent_session_id: info.id };
  const childView = createView(childInfo);
  childView.blocks = readOnlyView.blocks;
  useTranscript.setState({ bySession: { [childInfo.id]: childView } });
  const childThread = render(
    <TooltipProvider>
      <ChatThread sessionId={childInfo.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(childThread.queryByRole("button", { name: "Fork & edit" })).toBeNull();
  expect(childThread.queryByRole("button", { name: "Fork from here" })).toBeNull();
  childThread.unmount();
  forkSpy.mockRestore();
});

it("空助手回复与历史空条目明确展示错误提示与重试按钮，不静默留白", async () => {
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  // 1) 实时收到无正文的 Refusal 尾注：渲染可见提示与 Retry 按钮。
  const liveView = createView(info);
  liveView.blocks = [
    { kind: "user", id: "u1", text: "带图提问", images: [], atMs: 1 },
    { kind: "footer", id: "f1", finishReason: "Refusal", atMs: 2 },
  ];
  useTranscript.setState({ bySession: { [info.id]: liveView } });
  const liveThread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(liveThread.getByText("模型未返回任何内容（Model refused）")).toBeTruthy();
  expect(liveThread.getAllByRole("button", { name: "Retry" }).length).toBeGreaterThanOrEqual(1);
  liveThread.unmount();

  // 2) 历史回放中的空 assistant 条目：entriesToBlocks 保留空尾注，界面可见且可重试。
  const historyView = createView(info);
  historyView.blocks = entriesToBlocks([
    { id: "e1", at_ms: 1, message: { role: "User", content: [{ Text: "旧提问" }] } },
    { id: "e2", at_ms: 2, message: { role: "Assistant", content: [] } },
  ]);
  useTranscript.setState({ bySession: { [info.id]: historyView } });
  const historyThread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  expect(historyThread.getByText("模型未返回任何内容")).toBeTruthy();
  expect(historyThread.getAllByRole("button", { name: "Retry" }).length).toBeGreaterThanOrEqual(1);
  historyThread.unmount();
});

it("点击 Resume 立即显示工作状态，回撤期间不重复提交，启动失败后可再试", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u", text: "继续任务", images: [], atMs: 0 },
    { kind: "footer", id: "f", finishReason: "Cancelled", atMs: 1 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const pending = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "session/retry") return pending.promise;
    return { sessions: [] };
  });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  fireEvent.click(thread.getByRole("button", { name: "Resume" }));
  expect(call).toHaveBeenCalledWith("session/retry", { session_id: info.id });
  expect(thread.queryByRole("button", { name: /^(Resume|Retry)$/ })).toBeNull();
  expect(thread.getByText("Working")).toBeTruthy();
  act(() => {
    useTranscript.getState().mutate(info.id, (current) => {
      applyUpdate(current, {
        type: "operation_started",
        kind: "retry",
        operation_id: "op",
        started_at_ms: 2,
      });
      applyUpdate(current, { type: "prompt_rewound", replayed_tools: false });
    });
    void actions.retrySession(info.id);
  });
  expect(thread.getByText("Working")).toBeTruthy();
  expect(call.mock.calls.filter(([method]) => method === "session/retry")).toHaveLength(1);
  await act(async () => pending.reject(new Error("启动失败")));
  expect(thread.getByRole("button", { name: "Retry" })).toBeTruthy();
  expect(thread.queryByText("Working")).toBeNull();
  thread.unmount();
});

// 同一轮分别经实时尾注与历史协议恢复，均应在折叠外显示唯一的恢复入口。
it.each([false, true])("中断原因与恢复入口常显，过程保持折叠，历史回放=%s", async (history) => {
  usePrefs.setState({ workCollapse: "all" });
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const retry = vi.spyOn(actions, "retrySession").mockResolvedValue(undefined);
  for (const [reason, label] of [
    [undefined, "任务在完成前中断"],
    ["Cancelled", "任务已取消"],
    ["Length", "达到输出长度上限，回答未完成"],
    ["Stop", undefined],
  ] as const) {
    const view = createView(info);
    view.blocks = entriesToBlocks([
      { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "执行任务" }] } },
      {
        id: "a",
        at_ms: 1000,
        finish_reason: "ToolCalls",
        message: {
          role: "Assistant",
          content: [
            { ToolCall: { id: "call", name: "read", arguments: '{"path":"example.txt"}' } },
          ],
        },
      },
      {
        id: "t",
        at_ms: 2000,
        message: {
          role: "Tool",
          content: [{ ToolResult: { tool_call_id: "call", content: "文件内容", is_error: false } }],
        },
        finish_reason: history ? reason : undefined,
      },
    ]);
    if (!history && reason) {
      view.blocks.push({ kind: "footer", id: "f", atMs: 2000, finishReason: reason });
    }
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(
      <TooltipProvider>
        <ChatThread sessionId={info.id} />
      </TooltipProvider>,
    );
    await act(async () => {});
    expect(thread.getByRole("button", { name: /Worked/ }).getAttribute("aria-expanded")).toBe(
      "false",
    );
    expect(thread.queryByText("文件内容")).toBeNull();
    if (label) {
      expect(thread.getByText(label).closest(".opacity-0")).toBeNull();
      expect(thread.getAllByRole("button", { name: /^(Resume|Retry)$/ })).toHaveLength(1);
      const button = thread.getByRole("button", {
        name: reason === "Cancelled" ? "Resume" : "Retry",
      });
      expect(button.closest(".opacity-0")).toBeNull();
      fireEvent.click(button);
      expect(retry).toHaveBeenCalledWith(info.id);
      // 只读会话仍能看到原因，但不提供写操作。
      act(() => useTranscript.setState({ bySession: { [info.id]: { ...view, readOnly: true } } }));
      expect(thread.getByText(label)).toBeTruthy();
      expect(thread.queryByRole("button", { name: /^(Resume|Retry)$/ })).toBeNull();
    } else {
      expect(thread.queryByRole("button", { name: /^(Resume|Retry)$/ })).toBeNull();
      expect(thread.queryByText("任务在完成前中断")).toBeNull();
    }
    thread.unmount();
  }
});

it("回合完成后便签仍位于两段工作之间，折叠不改变顺序", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const view = createView(info);
  applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
  view.blocks = [
    { kind: "user", id: "u", text: "检查", images: [], atMs: 0 },
    { kind: "reasoning", id: "r1", text: "前一段" },
    { kind: "note", id: "n", command: "/session", tone: "info", text: "会话信息", atMs: 1 },
    { kind: "reasoning", id: "r2", text: "后一段" },
    { kind: "text", id: "t", text: "完成", startMs: 2, endMs: 2 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  const noteButton = thread.getByRole("button", { name: /\/session/ });
  const checkOrder = () => {
    const folds = thread.getAllByRole("button", { name: /Worked/ });
    expect(folds).toHaveLength(2);
    expect(
      folds[0].compareDocumentPosition(noteButton) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      noteButton.compareDocumentPosition(folds[1]) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  };
  checkOrder();
  act(() =>
    useTranscript.getState().mutate(info.id, (current) => {
      current.running = false;
      current.live = null;
      current.blocks.push({ kind: "footer", id: "f", atMs: 2, finishReason: "Stop" });
    }),
  );
  checkOrder();
  expect(thread.getByRole("button", { name: /\/session/ })).toBe(noteButton);
  expect(thread.queryByRole("button", { name: /Refresh|Dismiss/ })).toBeNull();
  thread.unmount();
});

it.each(["工具之间", "正文之后", "仅压缩"] as const)(
  "压缩在工作流原位更新并随工作段折叠：%s",
  async (position) => {
    usePrefs.setState({ workCollapse: "all" });
    vi.stubGlobal(
      "ResizeObserver",
      class {
        observe() {}
        unobserve() {}
        disconnect() {}
      },
    );
    useI18n.setState({ locale: "zh" });
    const view = createView(info);
    const entries: TranscriptEntry[] = [
      { id: "u", at_ms: 1000, message: { role: "User", content: [{ Text: "检查代码" }] } },
    ];
    const toolEntry = (id: string, path: string, at_ms: number): TranscriptEntry => ({
      id,
      at_ms,
      message: {
        role: "Assistant",
        content: [{ ToolCall: { id, name: "read", arguments: JSON.stringify({ path }) } }],
      },
    });
    if (position === "工具之间") entries.push(toolEntry("before", "before.rs", 2000));
    if (position === "正文之后") {
      entries.push({
        id: "text",
        at_ms: 2000,
        message: { role: "Assistant", content: [{ Text: "压缩前的说明" }] },
        response: { model: "m", text_spans: [{ start_ms: 1500, end_ms: 2000 }] },
      });
    }
    view.blocks = entriesToBlocks(entries);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 1000 });
    applyUpdate(view, { type: "context_compaction_started" });
    useTranscript.setState({ bySession: { [info.id]: view } });
    const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
    await act(async () => {});
    const fold = thread.getByRole("button", { name: /^Compacting context/ });
    const divider = thread.getByRole("status");
    expect(fold.parentElement?.parentElement?.contains(divider)).toBe(true);
    expect(thread.getByText("正在压缩上下文…")).toBeTruthy();

    const compaction = {
      method: "shake",
      tokens_before: 268_000,
      tokens_after: 93_000,
      duration_ms: 257,
      full: false,
    };
    act(() =>
      useTranscript.getState().mutate(info.id, (current) => {
        applyUpdate(current, { type: "context_compacted", entry_id: "cmp", ...compaction });
      }),
    );
    expect(thread.getByRole("status")).toBe(divider);
    expect(thread.getByText("上下文已裁剪")).toBeTruthy();
    fireEvent.click(fold);
    await waitFor(() => expect(thread.queryByRole("status")).toBeNull());
    fireEvent.click(fold);
    expect(thread.getByText(/268k → 93k/)).toBeTruthy();

    // 从 checkpoint 回放同一工作段：工具前后顺序不变，正文后仅有压缩时也不能被提到正文之前。
    entries.push({
      id: "cmp",
      at_ms: 3000,
      message: { role: "Custom", content: [] },
      compaction,
    });
    if (position === "工具之间") entries.push(toolEntry("after", "after.rs", 3500));
    act(() =>
      useTranscript.getState().mutate(info.id, (current) => {
        current.running = false;
        current.live = null;
        current.blocks = [
          ...entriesToBlocks(entries),
          { kind: "footer", id: "f", atMs: 4000, finishReason: "Stop" },
        ];
      }),
    );
    await waitFor(() => {
      expect(thread.queryByRole("status")).toBeNull();
      expect(thread.getByRole("button", { name: /^Worked/ }).getAttribute("aria-expanded")).toBe(
        "false",
      );
    });
    if (position === "正文之后") expect(thread.getByText("压缩前的说明")).toBeTruthy();
    fireEvent.click(thread.getByRole("button", { name: /^Worked/ }));
    if (position === "正文之后") {
      expect(thread.getAllByRole("button", { name: /^Worked/ })).toHaveLength(1);
      expect(
        thread.getByText("压缩前的说明").compareDocumentPosition(thread.getByRole("status")) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    } else if (position === "工具之间") {
      const status = thread.getByRole("status");
      expect(
        thread.getByRole("button", { name: /Read before.rs/ }).compareDocumentPosition(status) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
      expect(
        status.compareDocumentPosition(thread.getByRole("button", { name: /Read after.rs/ })) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
    }
    expect(thread.getAllByText("上下文已裁剪")).toHaveLength(1);
    thread.unmount();
  },
);

it("本地命令 Note 支持结构化视图与折叠，上一轮 Resume 常显、压缩明细随工作流展开", async () => {
  usePrefs.setState({ workCollapse: "all" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  useI18n.setState({ locale: "zh" });
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u1", text: "分析代码", images: [], atMs: 1000 },
    {
      kind: "status",
      id: "cmp-1",
      tone: "info",
      text: "Context 已压缩",
      compaction: {
        phase: "done",
        method: "soft",
        tokensBefore: 120_000,
        tokensAfter: 24_000,
        durationMs: 6_250,
        full: true,
        stages: [
          { method: "shake", tokens_before: 120_000, tokens_after: 100_000 },
          { method: "soft", tokens_before: 100_000, tokens_after: 24_000 },
        ],
      },
    },
    {
      kind: "status",
      id: "cmp-2",
      tone: "info",
      text: "Context 已裁剪",
      compaction: {
        phase: "done",
        // 复用上一份 soft 摘要载体时，真实步骤名以 stages[0].method 为准。
        method: "soft",
        tokensBefore: 54_000,
        tokensAfter: 44_000,
        durationMs: 43,
        full: false,
        stages: [{ method: "shake", tokens_before: 54_000, tokens_after: 44_000 }],
      },
    },
    { kind: "footer", id: "f1", atMs: 2000, finishReason: "Cancelled" },
    {
      kind: "note",
      id: "note-debug",
      command: "/debuginfo",
      tone: "info",
      text: "Tool Usage\nedit: 10 calls",
      atMs: 3000,
      body: {
        kind: "debug-info",
        data: {
          text: "Tool Usage\nedit: 10 calls",
          compactions: 3,
          compaction_history: [
            { method: "soft", tokens_before: 120_000, tokens_after: 24_000, duration_ms: null },
            {
              method: "soft",
              tokens_before: 269_340,
              tokens_after: 163_047,
              duration_ms: 391,
              full: false,
              stages: [{ method: "shake", tokens_before: 269_340, tokens_after: 163_047 }],
            },
            {
              method: "soft",
              tokens_before: 180_000,
              tokens_after: 40_000,
              duration_ms: 4_200,
              full: true,
              stages: [
                { method: "shake", tokens_before: 180_000, tokens_after: 110_000 },
                { method: "soft", tokens_before: 110_000, tokens_after: 40_000 },
              ],
            },
          ],
          tools: [
            {
              name: "edit",
              counts: { calls: 10, completed: 7, error: 3, denied: 0, cancelled: 0, pending: 0 },
            },
          ],
          total: { calls: 10, completed: 7, error: 3, denied: 0, cancelled: 0, pending: 0 },
        },
      },
    },
  ];
  view.running = false;
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={info.id} />
    </TooltipProvider>,
  );
  await act(async () => {});
  // 独立 Note 不影响前一个回合的 Resume；压缩分隔条随工作流折叠，展开后仍可查看明细。
  expect(thread.getByRole("button", { name: "Resume" })).toBeTruthy();
  expect(thread.queryByText("上下文已压缩")).toBeNull();
  expect(thread.queryByText("上下文已裁剪")).toBeNull();
  fireEvent.click(thread.getByRole("button", { name: /^Worked/ }));
  expect(thread.getByText("上下文已压缩")).toBeTruthy();
  expect(thread.getByText(/120k → 24k/)).toBeTruthy();
  expect(thread.getByText(/6.2s/)).toBeTruthy();
  // 只裁剪历史时改用「已裁剪」措辞。
  expect(thread.getByText("上下文已裁剪")).toBeTruthy();
  // 多阶段时悬停或键盘聚焦浮层逐段列出各阶段的前后 token 与净变化。
  const trigger = thread.getByText("上下文已压缩").closest("[data-slot=tooltip-trigger]");
  expect(trigger?.getAttribute("tabindex")).toBe("0");
  fireEvent.focus(trigger as HTMLElement);
  await act(async () => {});
  const tip = thread.getByRole("tooltip").textContent ?? "";
  expect(tip).toContain("shake120k→100k−20k");
  expect(tip).toContain("soft100k→24k−76k");
  // 单阶段裁剪即使复用了 soft 载体，浮层仍应展示实际步骤名 shake。
  fireEvent.blur(trigger as HTMLElement);
  const trimTrigger = thread.getByText("上下文已裁剪").closest("[data-slot=tooltip-trigger]");
  expect(trimTrigger?.getAttribute("tabindex")).toBe("0");
  fireEvent.focus(trimTrigger as HTMLElement);
  await waitFor(() =>
    expect(thread.getByRole("tooltip").textContent).toBe("shake · 54,000 → 44,000 tokens · 43ms"),
  );
  expect(thread.getByRole("button", { name: "Resume" })).toBeTruthy();
  // `/debuginfo` 结构化表展示工具、成功率与压缩数，且无非零 Denied 时不显示 Denied 列。
  expect(thread.getByText("/debuginfo")).toBeTruthy();
  expect(thread.getByText("edit")).toBeTruthy();
  expect(thread.getAllByText("70.0%").length).toBeGreaterThanOrEqual(1);
  expect(thread.queryByText("Denied")).toBeNull();
  // 明细来自命令快照，即使对应的压缩条未加载，也保持顺序、精确数值与旧记录缺省耗时。
  fireEvent.blur(trimTrigger as HTMLElement);
  const historyTrigger = thread.getByText("Compactions").closest("[data-slot=tooltip-trigger]");
  expect(historyTrigger?.getAttribute("tabindex")).toBe("0");
  fireEvent.focus(historyTrigger as HTMLElement);
  await waitFor(() => {
    const rows = thread.getByRole("tooltip").querySelectorAll("li");
    expect(Array.from(rows, (row) => row.textContent)).toEqual([
      "soft · 120,000 → 24,000 tokens",
      "shake · 269,340 → 163,047 tokens · 391ms",
      "shake → soft · 180,000 → 40,000 tokens · 4.2s",
    ]);
  });
  fireEvent.blur(historyTrigger as HTMLElement);
  // 折叠后隐藏表格并显示单行摘要，折叠状态写回块数据（虚拟行卸载后仍保持）。
  fireEvent.click(thread.getByRole("button", { name: /\/debuginfo/ }));
  await waitFor(() => expect(thread.queryByText("edit")).toBeNull());
  expect(thread.getByText(/10 calls · 70.0% success/)).toBeTruthy();
  expect(
    useTranscript.getState().bySession[info.id].blocks.find((b) => b.id === "note-debug"),
  ).toMatchObject({ open: false });
  thread.unmount();
});

it.each([
  undefined,
  [],
  [{ method: "shake", tokens_before: 269_340, tokens_after: 163_047, duration_ms: 391 }],
])("无工具调用时压缩记录入口兼容旧快照与空历史：%j", async (history) => {
  useI18n.setState({ locale: "zh" });
  const note = render(
    <NoteBlockCard
      sessionId={info.id}
      block={{
        kind: "note",
        id: "note-empty-debug",
        command: "/debuginfo",
        tone: "info",
        text: "",
        atMs: 0,
        body: {
          kind: "debug-info",
          data: {
            text: "",
            tools: [],
            total: { calls: 0, completed: 0, error: 0, denied: 0, cancelled: 0, pending: 0 },
            compactions: history?.length ?? 1,
            compaction_history: history,
          },
        },
      }}
    />,
    { wrapper: TooltipProvider },
  );
  const count = note.getByText(/上下文压缩：/);
  const trigger = count.closest("[data-slot=tooltip-trigger]");
  if (history?.length) {
    expect(trigger?.getAttribute("tabindex")).toBe("0");
    fireEvent.focus(trigger as HTMLElement);
    await waitFor(() =>
      expect(note.getByRole("tooltip").textContent).toBe(
        "shake · 269,340 → 163,047 tokens · 391ms",
      ),
    );
  } else {
    expect(trigger).toBeNull();
    expect(note.queryByRole("tooltip")).toBeNull();
  }
  note.unmount();
});

function mockThreadResize() {
  // 同一 DOM 元素会被 StickToBottom、TurnRail 等多个 ResizeObserver 同时观察，须按实例保存全部回调。
  const entries = new Map<
    Element,
    Set<{ observer: ResizeObserver; callback: ResizeObserverCallback }>
  >();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      private readonly targets = new Set<Element>();
      private readonly record: { observer: ResizeObserver; callback: ResizeObserverCallback };
      constructor(callback: ResizeObserverCallback) {
        this.record = { observer: this as unknown as ResizeObserver, callback };
      }
      observe(target: Element) {
        this.targets.add(target);
        let set = entries.get(target);
        if (!set) {
          set = new Set();
          entries.set(target, set);
        }
        set.add(this.record);
      }
      unobserve(target: Element) {
        this.targets.delete(target);
        const set = entries.get(target);
        if (!set) return;
        set.delete(this.record);
        if (set.size === 0) entries.delete(target);
      }
      disconnect() {
        for (const target of this.targets) {
          const set = entries.get(target);
          if (!set) continue;
          set.delete(this.record);
          if (set.size === 0) entries.delete(target);
        }
        this.targets.clear();
      }
    },
  );
  return {
    has(target: Element) {
      return (entries.get(target)?.size ?? 0) > 0;
    },
    notify(target: Element, list: ResizeObserverEntry[]) {
      const set = entries.get(target);
      if (!set) return;
      for (const { observer, callback } of [...set]) {
        callback(list, observer);
      }
    },
  };
}

it("容器改宽后保留长回复的实测高度，图表撑高时下一轮继续下移", () => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  const observers = mockThreadResize();
  const view = createView(info);
  view.blocks = [
    { kind: "user", id: "u1", text: "第一轮", images: [], atMs: 1 },
    { kind: "text", id: "a1", text: "长回复" },
    { kind: "user", id: "u2", text: "第二轮", images: [], atMs: 2 },
  ];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  try {
    const scroller = thread.container.querySelector('[role="log"] > .overflow-auto');
    const first = thread.getByText("第一轮").closest<HTMLElement>("[data-index]");
    const next = thread.getByText("第二轮").closest<HTMLElement>("[data-index]");
    if (!scroller || !first || !next) throw new Error("缺少滚动容器或虚拟行");
    const resize = (target: Element, width: number, height: number) =>
      act(() => {
        observers.notify(target, [
          {
            target,
            contentRect: { width, height },
            borderBoxSize: [{ inlineSize: width, blockSize: height }],
          } as unknown as ResizeObserverEntry,
        ]);
      });
    const stack = first.parentElement;
    expect(next.previousElementSibling).toBe(first);
    expect(stack?.classList.contains("flex-col")).toBe(true);
    expect(stack?.style.gap).toBe("32px");
    expect(first.classList.contains("absolute")).toBe(false);
    expect(next.classList.contains("absolute")).toBe(false);

    // 侧栏收起后容器变宽，但正文仍在最大列宽，浏览器不会再次通知行高。
    resize(first, 768, 1200);
    resize(next, 768, 300);
    const expectHeight = (firstHeight: number) =>
      expect(stack?.parentElement?.style.height).toBe(`${32 + firstHeight + 32 + 300 + 64}px`);
    expectHeight(1200);
    resize(scroller, 1280, 640);
    act(() => vi.advanceTimersToNextFrame());
    expectHeight(1200);
    resize(first, 768, 1800);
    expectHeight(1800);
  } finally {
    thread.unmount();
  }
});

function renderLiveThread(running = true) {
  vi.useFakeTimers();
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(false);
  const focused = vi.spyOn(document, "hasFocus").mockReturnValue(true);
  const observers = mockThreadResize();
  const view = createView(info);
  view.running = running;
  view.blocks = [{ kind: "user", id: "u", text: "长任务", images: [], atMs: 1 }];
  useTranscript.setState({ bySession: { [info.id]: view } });
  const thread = render(<ChatThread sessionId={info.id} />, { wrapper: TooltipProvider });
  const scroller = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
  const content = scroller?.firstElementChild;
  if (!scroller || !content || !observers.has(content)) {
    throw new Error("缺少滚动容器或内容高度观察器");
  }
  return { thread, scroller, content, observers, hidden, focused };
}

it("上翻时主动发送立即回到最新并跟随回复，再次上翻后不受回执和自动提示影响", async () => {
  const { thread, scroller, content, observers } = renderLiveThread(false);
  const response = Promise.withResolvers<unknown>();
  vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "session/prompt") return response.promise;
    if (method === "session/history")
      return { type: "page", page: { entries: [], has_more: false } };
    return { sessions: [] };
  });
  try {
    let height = 2600;
    Object.defineProperties(scroller, {
      clientHeight: { value: 600 },
      scrollHeight: { get: () => height },
    });
    const measure = () =>
      act(() => observers.notify(content, [{ contentRect: { height } } as ResizeObserverEntry]));
    const readHistory = () => {
      fireEvent.wheel(scroller, { deltaY: -120 });
      fireEvent.scroll(scroller, { target: { scrollTop: 350 } });
    };
    measure();
    await act(() => vi.advanceTimersByTimeAsync(600));
    fireEvent.scroll(scroller);
    readHistory();
    await act(async () => {
      void actions.sendPrompt(info.id, [{ type: "text", text: "新消息" }]);
    });
    expect(thread.getByText("新消息")).toBeTruthy();
    expect(scroller.scrollTop).toBe(2000);

    await act(() => vi.advanceTimersByTimeAsync(50));
    height += 500;
    measure();
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(2500);

    readHistory();
    await act(async () => response.resolve({}));
    await act(() =>
      actions.sendPrompt(info.id, [{ type: "text", text: "自动执行计划" }], { automatic: true }),
    );
    height += 500;
    measure();
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(350);
  } finally {
    response.resolve({});
    thread.unmount();
  }
});

it("作答收起提问托盘后继续跟随工作流，输入区变高时也保持贴底", async () => {
  const { thread, scroller, content, observers } = renderLiveThread();
  try {
    let viewport = 360;
    let height = 2600;
    Object.defineProperties(scroller, {
      clientHeight: { get: () => viewport },
      scrollHeight: { get: () => height },
    });
    const resize = (target: Element, size: number) =>
      act(() => {
        observers.notify(target, [
          {
            target,
            contentRect: { height: size },
            borderBoxSize: [{ inlineSize: 768, blockSize: size }],
          } as unknown as ResizeObserverEntry,
        ]);
      });
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(2240);
    fireEvent.scroll(scroller);

    // 作答后视口变高，浏览器把 scrollTop 夹到新底部，正文稍后才追加工具结果。
    viewport = 600;
    scroller.scrollTop = height - viewport;
    fireEvent.scroll(scroller);
    resize(scroller, viewport);
    await act(() => vi.advanceTimersByTimeAsync(80));
    height += 300;
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(height - viewport);

    // 只有输入区或待发队列变高，正文不变，也要露出最后一行。
    viewport = 450;
    resize(scroller, viewport);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(height - viewport);

    // 工作段折叠时 scroll 也可能晚于尺寸通知到达，仍处于底部就不应脱离跟随。
    fireEvent.scroll(scroller);
    height -= 300;
    scroller.scrollTop = height - viewport;
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(80));
    fireEvent.scroll(scroller);
    await act(() => vi.advanceTimersByTimeAsync(80));
    height += 200;
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(height - viewport);

    // 上翻后即使视口变高到距底部只剩 30px，也不能抢走阅读位置。
    fireEvent.wheel(scroller, { deltaY: -120 });
    fireEvent.scroll(scroller, { target: { scrollTop: 2170 } });
    viewport = 600;
    resize(scroller, viewport);
    height += 200;
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(2170);

    // 用户滚回底部与下一段内容到达在同一帧。
    fireEvent.scroll(scroller, { target: { scrollTop: height - viewport } });
    height += 200;
    resize(content, height);
    await act(() => vi.advanceTimersByTimeAsync(600));
    expect(scroller.scrollTop).toBe(height - viewport);
  } finally {
    thread.unmount();
  }
});

it("前台平滑跟随，切回页面和重同步时立即贴底，向上阅读时不抢位置", async () => {
  const { thread, scroller, content, observers, hidden, focused } = renderLiveThread();
  try {
    let height = 2600;
    Object.defineProperties(scroller, {
      clientHeight: { value: 600 },
      scrollHeight: { get: () => height },
    });
    scroller.style.overflow = "auto";
    const measure = () =>
      act(() => {
        observers.notify(content, [{ contentRect: { height } } as ResizeObserverEntry]);
      });
    measure();
    await act(() => vi.advanceTimersByTimeAsync(600));
    height = 3600;
    measure();
    await act(() => vi.advanceTimersByTimeAsync(48));
    expect(scroller.scrollTop).toBeGreaterThan(2000);
    expect(scroller.scrollTop).toBeLessThan(3000);

    // 弹簧还没停就切走；后台没有动画帧，也没有新的高度通知。
    hidden.mockReturnValue(true);
    fireEvent(document, new Event("visibilitychange"));
    height = 5600;
    hidden.mockReturnValue(false);
    fireEvent(document, new Event("visibilitychange"));
    expect(scroller.scrollTop).toBe(5000);

    focused.mockReturnValue(false);
    fireEvent(window, new Event("blur"));
    height = 6600;
    focused.mockReturnValue(true);
    fireEvent(window, new Event("focus"));
    expect(scroller.scrollTop).toBe(6000);

    fireEvent(window, new Event("pagehide"));
    height = 7600;
    fireEvent(window, new Event("pageshow"));
    expect(scroller.scrollTop).toBe(7000);

    act(() => useSubscriptions.setState({ syncing: { [info.id]: true } }));
    await act(() => vi.advanceTimersByTimeAsync(800));
    height = 8600;
    act(() => useSubscriptions.setState({ syncing: {} }));
    expect(scroller.scrollTop).toBe(8000);
    await act(() => vi.advanceTimersByTimeAsync(600));
    height = 9100;
    measure();
    await act(() => vi.advanceTimersByTimeAsync(48));
    expect(scroller.scrollTop).toBeGreaterThan(8000);
    expect(scroller.scrollTop).toBeLessThan(8500);

    fireEvent.wheel(scroller, { deltaY: -120 });
    scroller.scrollTop = 3200;
    fireEvent(window, new Event("blur"));
    height = 9600;
    fireEvent(window, new Event("focus"));
    expect(scroller.scrollTop).toBe(3200);
  } finally {
    thread.unmount();
    useSubscriptions.setState({ syncing: {} });
  }
});

it("切换长会话时首帧直达底部、切回保留上次阅读位置，并在 drop 时清理快照", async () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const ioObserve = vi.fn();
  let historyMargin: string | undefined;
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      constructor(_: IntersectionObserverCallback, options?: IntersectionObserverInit) {
        historyMargin = options?.rootMargin;
      }
      observe = ioObserve;
      disconnect() {}
    },
  );
  // jsdom 下元素 offsetHeight 默认为 0，给虚拟行提供非估高（320px != 240px）的实测值，
  // 从而真实触发 itemSizeCache 写入并验证 takeSnapshot / initialMeasurementsCache 往返。
  const origOffsetHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight");
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    get(this: HTMLElement) {
      return this.hasAttribute("data-index") ? 320 : 0;
    },
  });

  const loadOlderSpy = vi.spyOn(lifecycle, "loadOlder").mockResolvedValue(undefined);
  const longInfo: SessionInfo = { ...info, id: "long-scroll-session" };
  const otherInfo: SessionInfo = { ...info, id: "other-scroll-session" };

  const longView = createView(longInfo);
  longView.hasMore = true;
  longView.beforeEntryId = "u-0";
  longView.blocks = Array.from({ length: 20 }, (_, i) => [
    { kind: "user" as const, id: `u-${i}`, text: `第 ${i} 轮提问`, images: [], atMs: i * 10 },
    { kind: "text" as const, id: `a-${i}`, text: `第 ${i} 轮回答` },
  ]).flat();

  const otherView = createView(otherInfo);
  otherView.blocks = [
    { kind: "user", id: "ou-0", text: "另一个短会话", images: [], atMs: 1 },
    { kind: "text", id: "oa-0", text: "短回复" },
  ];

  useTranscript.setState({
    bySession: { [longInfo.id]: longView, [otherInfo.id]: otherView },
  });

  const previousStatus = useConnection.getState().status;
  useConnection.setState({ status: "online" });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={longInfo.id} />
    </TooltipProvider>,
  );

  try {
    // 1. 首次进入长会话：首帧直接渲染末尾轮次而非第 0 轮顶部，不挂载 LoadOlder 哨兵。
    expect(thread.getByText("第 19 轮回答")).toBeTruthy();
    expect(thread.queryByText("第 0 轮提问")).toBeNull();
    expect(ioObserve).not.toHaveBeenCalled();
    expect(loadOlderSpy).not.toHaveBeenCalled();

    const scroller = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
    expect(scroller).not.toBeNull();
    if (!scroller) throw new Error("missing scroller");

    // 模拟真实布局尺寸与用户向上滚停在中间阅读，然后切去其他会话。
    let currentScrollTop = 6600;
    Object.defineProperties(scroller, {
      clientHeight: { get: () => 600, configurable: true },
      scrollHeight: { get: () => 7200, configurable: true },
      scrollTop: {
        get: () => currentScrollTop,
        set: (value: number) => {
          currentScrollTop = value;
        },
        configurable: true,
      },
    });
    scroller.style.overflow = "auto";
    await act(async () => {
      fireEvent.scroll(scroller);
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    currentScrollTop = 2300;
    await act(async () => {
      fireEvent.wheel(scroller, { deltaY: -120 });
      fireEvent.scroll(scroller);
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
    // 向上滚动时，顶部入口要在第 0 轮进入渲染窗口前就开始观察。
    expect(thread.queryByText("第 0 轮提问")).toBeNull();
    expect(historyMargin).toBe("1600px 0px 0px 0px");
    currentScrollTop = 3200;
    fireEvent.scroll(scroller);
    // 浮动按钮的动画容器与正文滚动区分别占据独立层，正文的粘性标题不能越层遮挡按钮。
    const scrollButton = await thread.findByRole("button", { name: "Scroll to bottom" });
    expect(scroller.classList.contains("isolate")).toBe(true);
    expect(scroller.parentElement?.classList.contains("isolate")).toBe(true);
    expect(scrollButton.parentElement?.parentElement).toBe(scroller.parentElement);
    expect(scrollButton.parentElement?.classList.contains("z-30")).toBe(true);

    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={otherInfo.id} />
      </TooltipProvider>,
    );
    expect(thread.getByText("另一个短会话")).toBeTruthy();

    const saved = getThreadScroll(longInfo.id, false);
    expect(saved).toBeDefined();
    if (!saved) throw new Error("missing saved scroll snapshot");
    expect(saved.atBottom).toBe(false);
    expect(saved.offset).toBe(3200);
    expect(saved.anchorKey).toBeTruthy();
    expect(saved.measurements.some((item) => item.size === 320)).toBe(true);

    // 验证离开期间顶部 prepend 更早轮次时，按 anchorKey 能精准补偿新增高度。
    const rowsBefore = Array.from({ length: 20 }, (_, i) => ({
      key: `turn:u-${i}`,
      estimate: 240,
    }));
    const rowsAfterPrepend = [
      { key: "turn:older-1", estimate: 240 },
      { key: "turn:older-2", estimate: 240 },
      ...rowsBefore,
    ];
    const metrics = { gap: 32, paddingStart: 104, paddingEnd: 64 };
    const beforeOffset = resolveInitialScrollOffset(rowsBefore, saved, metrics);
    const afterOffset = resolveInitialScrollOffset(rowsAfterPrepend, saved, metrics);
    expect(afterOffset - beforeOffset).toBe(2 * (240 + 32));

    // 2. 切回长会话：直接恢复到上次停住的阅读偏移，不被强行滚回底部。
    useTranscript.getState().mutate(longInfo.id, (view) => {
      view.running = true;
    });
    useSubscriptions.setState({ syncing: { [longInfo.id]: true } });
    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={longInfo.id} />
      </TooltipProvider>,
    );
    const restoredScroller = thread.container.querySelector<HTMLElement>(
      '[role="log"] > .overflow-auto',
    );
    expect(restoredScroller).not.toBeNull();
    if (!restoredScroller) throw new Error("missing restored scroller");
    expect(restoredScroller.scrollTop).toBe(saved.offset);
    expect(thread.queryByText("第 19 轮回答")).toBeNull();
    act(() => useSubscriptions.setState({ syncing: {} }));
    expect(restoredScroller.scrollTop).toBe(saved.offset);

    // 3. 滚回最底部再切走切回：恢复为贴底态并首帧直接呈现在末尾。
    let bottomScrollTop = 6600;
    Object.defineProperties(restoredScroller, {
      clientHeight: { get: () => 600, configurable: true },
      scrollHeight: { get: () => 7200, configurable: true },
      scrollTop: {
        get: () => bottomScrollTop,
        set: (value: number) => {
          bottomScrollTop = value;
        },
        configurable: true,
      },
    });
    await act(async () => {
      fireEvent.scroll(restoredScroller);
      await new Promise((resolve) => setTimeout(resolve, 10));
    });

    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={otherInfo.id} />
      </TooltipProvider>,
    );
    expect(getThreadScroll(longInfo.id, false)?.atBottom).toBe(true);
    expect(
      getThreadScroll(longInfo.id, false)?.measurements.some((item) => item.key === "turn:u-19"),
    ).toBe(false);

    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={longInfo.id} />
      </TooltipProvider>,
    );
    expect(thread.getByText("第 19 轮回答")).toBeTruthy();
    expect(thread.queryByText("第 0 轮提问")).toBeNull();

    // 4. 切回时仍在等 attach；旧的末尾不可见，迟到的工作快照直接从新末尾挂载。
    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={otherInfo.id} />
      </TooltipProvider>,
    );
    useSubscriptions.setState({ syncing: { [longInfo.id]: true } });
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={longInfo.id} />
      </TooltipProvider>,
    );
    act(() => vi.advanceTimersByTime(650));
    expect(thread.queryByText("第 19 轮回答")).toBeNull();
    act(() => {
      useTranscript.getState().mutate(longInfo.id, (view) => {
        for (let i = 20; i < 100; i++) {
          view.blocks.push({
            kind: "user",
            id: `u-${i}`,
            text: `第 ${i} 轮提问`,
            images: [],
            atMs: i,
          });
          view.blocks.push({ kind: "text", id: `a-${i}`, text: `第 ${i} 轮回答` });
        }
      });
      useSubscriptions.setState({ syncing: {} });
    });
    expect(thread.getByText("第 99 轮回答")).toBeTruthy();
    expect(thread.queryByText("第 19 轮回答")).toBeNull();

    // 没有滚动快照时也不能根据缓存的空闲状态提前显示旧内容。
    expect(getThreadScroll(otherInfo.id, false)).toBeUndefined();
    useSubscriptions.setState({ syncing: { [otherInfo.id]: true } });
    thread.rerender(
      <TooltipProvider>
        <ChatThread sessionId={otherInfo.id} />
      </TooltipProvider>,
    );
    expect(thread.queryByText("短回复")).toBeNull();
    act(() => useSubscriptions.setState({ syncing: {} }));
    expect(thread.getByText("短回复")).toBeTruthy();
  } finally {
    thread.unmount();
    useSubscriptions.setState({ syncing: {} });
    useConnection.setState({ status: previousStatus });
    if (origOffsetHeight) {
      Object.defineProperty(HTMLElement.prototype, "offsetHeight", origOffsetHeight);
    } else {
      Reflect.deleteProperty(HTMLElement.prototype, "offsetHeight");
    }
    useTranscript.getState().drop(longInfo.id);
    useTranscript.getState().drop(otherInfo.id);
  }

  // 5. drop 后清理会话滚动快照，不遗留内存。
  expect(getThreadScroll(longInfo.id, false)).toBeUndefined();
});

it.each([
  [true, 240],
  [false, 0],
] as const)("向上滚动补偿行高变化并保留跨页续接轮，后续页=%s，偏移=%s", async (hasMore, offset) => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  const rowObservers = mockThreadResize();
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );

  const rowHeights = new Map<string, number>([
    ["0", 800],
    ["1", 700],
    ["2", 700],
  ]);
  const origOffsetHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "offsetHeight");
  Object.defineProperty(HTMLElement.prototype, "offsetHeight", {
    configurable: true,
    get(this: HTMLElement) {
      const idx = this.getAttribute("data-index");
      return idx !== null ? (rowHeights.get(idx) ?? 240) : 0;
    },
  });

  const splitInfo: SessionInfo = { ...info, id: "split-prepend-scroll-session" };
  const view = createView(splitInfo);
  view.hasMore = true;
  view.beforeEntryId = "tail-a0";
  // 首轮缺用户块（被分页切在上一页），后两轮完整。
  view.blocks = [
    { kind: "text", id: "tail-a0", text: "续接轮正文" },
    { kind: "footer", id: "tail-f0", atMs: 10 },
    { kind: "user", id: "u-1", text: "第二轮提问", images: [], atMs: 20 },
    { kind: "text", id: "a-1", text: "第二轮正文" },
    { kind: "user", id: "u-2", text: "第三轮提问", images: [], atMs: 30 },
    { kind: "text", id: "a-2", text: "第三轮正文" },
  ];
  useTranscript.setState({ bySession: { [splitInfo.id]: view } });

  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={splitInfo.id} />
    </TooltipProvider>,
  );

  try {
    const scroller = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
    expect(scroller).not.toBeNull();
    if (!scroller) throw new Error("missing scroller");

    let currentScrollTop = 1800;
    const scrollToCalls: number[] = [];
    Object.defineProperties(scroller, {
      clientHeight: { get: () => 600, configurable: true },
      scrollHeight: { get: () => 2600, configurable: true },
      scrollTop: {
        get: () => currentScrollTop,
        set: (value: number) => {
          currentScrollTop = value;
        },
        configurable: true,
      },
    });
    scroller.scrollTo = ((arg: ScrollToOptions | number, y?: number) => {
      const top = typeof arg === "number" ? (y ?? 0) : (arg.top ?? 0);
      scrollToCalls.push(top);
      currentScrollTop = top;
    }) as HTMLElement["scrollTo"];

    // 1. 模拟向上滚动（scrollDirection = "backward"）到第 3 轮，此时首轮完全在视口之上。
    currentScrollTop = 1700;
    fireEvent.scroll(scroller);
    currentScrollTop = 1500;
    fireEvent.scroll(scroller);
    scrollToCalls.length = 0;

    // 2. 上方已测首轮发生异步高度变化（800 -> 1050，+250px）：应同步补偿 scrollTop +250。
    const row1Before = scroller.querySelector<HTMLElement>('[data-index="0"]');
    expect(row1Before).not.toBeNull();
    if (!row1Before) throw new Error("missing row 1");
    rowHeights.set("0", 1050);
    expect(rowObservers.has(row1Before)).toBe(true);
    await act(async () => {
      rowObservers.notify(row1Before, [
        {
          target: row1Before,
          borderBoxSize: [{ blockSize: 1050, inlineSize: 700 }],
        } as unknown as ResizeObserverEntry,
      ]);
    });
    expect(scrollToCalls.at(-1)).toBe(1750);

    // 3. 滚到首轮内部或顶部后，loadOlder 前插同一轮的用户块（首轮 id 从 tail-a0 变为 older-u0）：
    //    DOM 节点应原位复用，不因换 key 丢缓存导致 1050-240=+810px 的大幅跳动。
    currentScrollTop = offset;
    fireEvent.scroll(scroller);
    scrollToCalls.length = 0;
    await act(async () => {
      useTranscript.getState().mutate(splitInfo.id, (draft) => {
        draft.hasMore = hasMore;
        draft.blocks = [
          { kind: "user", id: "older-u0", text: "前插的提问", images: [], atMs: 0 },
          ...draft.blocks,
        ];
      });
    });
    const row1After = scroller.querySelector<HTMLElement>('[data-index="0"]');
    expect(row1After).toBe(row1Before);
    expect(scrollToCalls).toEqual([]);

    // 4. 模拟浏览器先执行 rAF 再执行 ResizeObserver：补回用户块使该行增高 +110px，合并标记仍须生效。
    act(() => vi.advanceTimersToNextFrame());
    rowHeights.set("0", 1160);
    await act(async () => {
      rowObservers.notify(row1Before, [
        {
          target: row1Before,
          borderBoxSize: [{ blockSize: 1160, inlineSize: 700 }],
        } as unknown as ResizeObserverEntry,
      ]);
    });
    expect(scrollToCalls.at(-1)).toBe(offset + 110);

    // 嵌套活动窗口下一帧才完成测量，不能只补偿第一次高度变化。
    fireEvent.scroll(scroller);
    act(() => vi.advanceTimersToNextFrame());
    rowHeights.set("0", 1660);
    await act(async () => {
      rowObservers.notify(row1Before, [
        {
          target: row1Before,
          borderBoxSize: [{ blockSize: 1660, inlineSize: 700 }],
        } as unknown as ResizeObserverEntry,
      ]);
    });
    expect(currentScrollTop).toBe(offset + 610);

    // 主动滚动后新的流式内容向下生长，不再跟随上一次前插。
    fireEvent.wheel(scroller, { deltaY: -120 });
    currentScrollTop -= 120;
    fireEvent.scroll(scroller);
    rowHeights.set("0", 1760);
    await act(async () => {
      rowObservers.notify(row1Before, [
        {
          target: row1Before,
          borderBoxSize: [{ blockSize: 1760, inlineSize: 700 }],
        } as unknown as ResizeObserverEntry,
      ]);
    });
    expect(currentScrollTop).toBe(offset + 490);
    thread.unmount();
    const saved = getThreadScroll(splitInfo.id, false);
    expect(saved?.anchorKey).toBe("turn:older-u0");
    expect(saved?.measurements.find((item) => item.key === "turn:older-u0")?.size).toBe(1760);
  } finally {
    thread.unmount();
    if (origOffsetHeight) {
      Object.defineProperty(HTMLElement.prototype, "offsetHeight", origOffsetHeight);
    } else {
      Reflect.deleteProperty(HTMLElement.prototype, "offsetHeight");
    }
    useTranscript.getState().drop(splitInfo.id);
  }
});

it.each([true, false])("快速上滚触顶后前插历史仍锚定原正文，后续页=%s", async (hasMore) => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.hasAttribute("data-index") ? 240 : 600;
  });
  const pageInfo = { ...info, id: "top-prepend-session" };
  const view = createView(pageInfo);
  view.hasMore = hasMore;
  view.blocks = Array.from({ length: 10 }, (_, i) => [
    { kind: "user" as const, id: `u-${i}`, text: `提问 ${i}`, images: [], atMs: i },
    { kind: "text" as const, id: `a-${i}`, text: `回复 ${i}` },
  ]).flat();
  useTranscript.setState({ bySession: { [pageInfo.id]: view } });
  saveThreadScroll(pageInfo.id, false, {
    atBottom: false,
    offset: 0,
    viewportHeight: 600,
    measurements: [],
  });
  const thread = render(<ChatThread sessionId={pageInfo.id} />, { wrapper: TooltipProvider });
  try {
    const scroller = thread.container.querySelector<HTMLElement>('[role="log"] > .overflow-auto');
    if (!scroller) throw new Error("缺少滚动容器");
    Object.defineProperties(scroller, {
      clientHeight: { value: 600, configurable: true },
      scrollHeight: { value: 6000, configurable: true },
    });
    scroller.scrollTo = ((options: ScrollToOptions) => {
      scroller.scrollTop = options.top ?? 0;
    }) as HTMLElement["scrollTo"];
    fireEvent.scroll(scroller);
    // 同时覆盖挂载后重同步才得知还有旧页的情况，加载入口仍须获得独立留白。
    if (!hasMore) {
      await act(async () => {
        useTranscript.getState().mutate(pageInfo.id, (draft) => {
          draft.hasMore = true;
        });
      });
    }
    const originalRow = thread.getByText("提问 0").closest<HTMLElement>("[data-index]");
    const stack = originalRow?.parentElement;
    if (!stack || !originalRow) throw new Error("缺少正文行");
    expect(stack.firstElementChild).toBe(originalRow);
    const before = Number.parseFloat(stack.style.top) - scroller.scrollTop;
    await act(async () => {
      useTranscript.getState().mutate(pageInfo.id, (draft) => {
        draft.hasMore = hasMore;
        draft.blocks = [
          { kind: "user", id: "older-u", text: "旧提问", images: [], atMs: -1 },
          { kind: "text", id: "older-a", text: "旧回复" },
          ...draft.blocks,
        ];
      });
    });
    // jsdom 不计算 flex 偏移，按新前插行的实测高度和轮间距还原原正文的位置。
    const olderRow = thread.getByText("旧提问").closest<HTMLElement>("[data-index]");
    if (!olderRow) throw new Error("缺少前插行");
    expect(originalRow.previousElementSibling).toBe(olderRow);
    const after =
      Number.parseFloat(stack.style.top) +
      olderRow.offsetHeight +
      Number.parseFloat(stack.style.gap) -
      scroller.scrollTop;
    expect(after).toBe(before);
    if (hasMore) expect(scroller.scrollTop).toBeGreaterThan(200);
  } finally {
    thread.unmount();
    useTranscript.getState().drop(pageInfo.id);
  }
});

it("超长单行或多行首行报错自动裁切摘要并在可滚动详情卡中展开完整原文，冷重启错误展示结构化诊断", async () => {
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const longFirstLine = `Upstream gateway error: ${"detail-token-".repeat(20)}TAIL_MARKER`;
  const multiLineLong = `${longFirstLine}\nsecond diagnostic line`;
  const view = createView({ ...info, id: "long-error-session" });
  view.blocks = [
    { kind: "user", id: "u1", text: "第一问", images: [], atMs: 1 },
    { kind: "status", id: "err-long", tone: "error", text: multiLineLong },
    { kind: "footer", id: "f1", finishReason: { Other: "error" }, atMs: 2 },
    { kind: "user", id: "u2", text: "第二问", images: [], atMs: 3 },
    {
      kind: "footer",
      id: "f2",
      finishReason: { Other: "error" },
      atMs: 4,
      failure: {
        category: "api",
        phase: "request",
        retryable: false,
        attempts: 1,
        http_status: 429,
      },
    },
  ];
  view.running = false;
  useTranscript.setState({ bySession: { [view.info.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={view.info.id} />
    </TooltipProvider>,
  );
  try {
    await act(async () => {});
    // 超长首行默认裁切，不把完整 TAIL_MARKER 直接塞进摘要行
    expect(thread.queryByText(/TAIL_MARKER/)).toBeNull();
    // 展开 Details 后在限高滚动容器中看到完整首行与后续行
    fireEvent.click(thread.getByRole("button", { name: "Details" }));
    const detailEl = thread.getByText(/TAIL_MARKER/);
    expect(detailEl.textContent).toContain("second diagnostic line");
    expect(detailEl.className).toContain("max-h-72");
    expect(detailEl.className).toContain("overflow-y-auto");
    // 零活动错误轮次显示结构化诊断而非「模型未返回任何内容（error）」
    expect(thread.getByText(/任务因错误中断 · HTTP 429/)).toBeTruthy();
    expect(thread.queryByText(/模型未返回任何内容/)).toBeNull();
  } finally {
    thread.unmount();
    useTranscript.getState().drop(view.info.id);
  }
});

it("历史终态错误在恢复运行或重连后不再滞留底部，工作流中途告警在原位滚动并随 Worked 折叠", async () => {
  usePrefs.setState({ workCollapse: "all" });
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const sessionInfo: SessionInfo = { ...info, id: "recovered-error-session" };
  const entries: TranscriptEntry[] = [
    { id: "u1", at_ms: 1000, message: { role: "User", content: [{ Text: "批量评审合并" }] } },
    {
      id: "a1",
      at_ms: 2000,
      message: {
        role: "Assistant",
        content: [
          { ToolCall: { id: "c-before", name: "read", arguments: '{"path":"before.rs"}' } },
        ],
      },
    },
    {
      id: "r1",
      at_ms: 2100,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "c-before", content: "ok", is_error: false } }],
      },
    },
    {
      id: "end-err",
      at_ms: 3000,
      message: { role: "Custom", content: [] },
      finish_reason: { Other: "error" },
      error: "HTTP 400 请求参数错误 · 当前会话模型已回复 105 轮，达到上限",
    },
    {
      id: "cmp",
      at_ms: 4000,
      message: { role: "Custom", content: [] },
      compaction: { method: "soft", tokens_before: 180_000, tokens_after: 30_000, full: true },
    },
    {
      id: "a2",
      at_ms: 5000,
      message: {
        role: "Assistant",
        content: [
          {
            ToolCall: {
              id: "c-after",
              name: "read",
              arguments: '{"path":"segment-0000.md"}',
            },
          },
        ],
      },
    },
    {
      id: "r2",
      at_ms: 5100,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "c-after", content: "ok", is_error: false } }],
      },
    },
  ];

  // 1. 恢复运行期间重连水合：历史 PromptEnd 错误不再滞留于 Working 下方。
  const view = createView(sessionInfo);
  view.blocks = entriesToBlocks(entries);
  hydrateLiveOperation(view, {
    operation_id: "op-resume",
    kind: "retry",
    phase: "running",
    prompt_id: "p2",
    started_at_ms: 4500,
  });
  useTranscript.setState({ bySession: { [sessionInfo.id]: view } });
  const thread = render(
    <TooltipProvider>
      <ChatThread sessionId={sessionInfo.id} />
    </TooltipProvider>,
  );
  try {
    await act(async () => {});
    expect(
      thread.getByRole("button", { name: /^Read segment-0000\.md/, expanded: true }),
    ).toBeTruthy();
    expect(thread.getByRole("button", { name: "Read segment-0000.md" })).toBeTruthy();
    expect(thread.queryByText(/当前会话模型已回复 105 轮/)).toBeNull();

    // 2. 运行中插入一条非致命告警并继续跑后续工具：告警留在 Working 内原位、位于后续工具之前，不卡在底部。
    await act(async () => {
      useTranscript.getState().mutate(sessionInfo.id, (current) => {
        applyUpdate(
          current,
          {
            type: "guard_notice",
            prompt_id: "p2",
            message: "检测到工具调用循环，已提示切换思路",
            terminal: false,
            transient: false,
          },
          5500,
        );
        applyUpdate(
          current,
          {
            type: "tool_started",
            prompt_id: "p2",
            tool_call_id: "c-later",
            name: "read",
            arguments: '{"path":"after-warn.rs"}',
          },
          6000,
        );
      });
    });
    const foldButton = thread.getByRole("button", { name: /Reading after-warn\.rs/ });
    const warnEl = thread.getByText("检测到工具调用循环，已提示切换思路");
    const laterToolButton = thread.getByRole("button", { name: /Read after-warn\.rs/ });
    expect(foldButton.parentElement?.parentElement?.contains(warnEl)).toBe(true);
    expect(
      warnEl.compareDocumentPosition(laterToolButton) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // 3. 轮次正常收尾（含冷回放重构建）：旧错误不回弹、中途告警收进 Worked、不误显 Retry。
    await act(async () => {
      useTranscript.getState().mutate(sessionInfo.id, (current) => {
        current.running = false;
        current.live = null;
        current.blocks = [
          ...entriesToBlocks(entries),
          { kind: "status", id: "mid-err", tone: "error", text: "上下文压缩失败: timeout" },
          {
            kind: "tool",
            id: "t-final",
            toolCallId: "c-final",
            name: "read",
            arguments: '{"path":"final.rs"}',
            status: "completed",
            isError: false,
            images: [],
            children: [],
            awaitingPermission: false,
            atMs: 6500,
          },
          { kind: "text", id: "ans", text: "全部处理完成", startMs: 7000, endMs: 7100 },
          { kind: "footer", id: "f-ok", finishReason: "Stop", atMs: 7100 },
        ];
      });
    });
    await waitFor(() => {
      expect(thread.getByText("全部处理完成")).toBeTruthy();
      expect(thread.queryByText(/当前会话模型已回复 105 轮/)).toBeNull();
      expect(thread.queryByText(/上下文压缩失败/)).toBeNull();
      expect(thread.queryByRole("button", { name: "Retry" })).toBeNull();
    });
    // 展开 Worked 可按原位查看中途压缩失败记录，但不出现已被恢复取代的历史 105 轮错误。
    fireEvent.click(thread.getByRole("button", { name: /^Worked/ }));
    expect(thread.getByText(/上下文压缩失败/)).toBeTruthy();
    expect(thread.queryByText(/当前会话模型已回复 105 轮/)).toBeNull();
  } finally {
    thread.unmount();
    useTranscript.getState().drop(sessionInfo.id);
  }
});

it("外层同步写入 scrollTop 后，嵌套 ThreadWindow 在首帧绘制前即按真实底部偏移挂载可见页", async () => {
  useTranscript.getState().ensureView(info);
  const root = document.createElement("div");
  let currentScrollTop = 0;
  Object.defineProperties(root, {
    clientHeight: { get: () => 600, configurable: true },
    scrollHeight: { get: () => 4000, configurable: true },
    scrollTop: {
      get: () => currentScrollTop,
      set: (value: number) => {
        currentScrollTop = value;
      },
      configurable: true,
    },
  });
  // 模拟嵌套列表位于长会话下方（origin = 2400），首帧子组件挂载时父级尚未把 scrollTop 对齐到底部。
  vi.spyOn(root, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 800, 600));
  const origGetRect = HTMLElement.prototype.getBoundingClientRect;
  const rectSpy = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(function (this: HTMLElement) {
      if (this === root) return new DOMRect(0, 0, 800, 600);
      return new DOMRect(0, 2400 - currentScrollTop, 800, 960);
    });
  const offsetHeightSpy = vi
    .spyOn(HTMLElement.prototype, "offsetHeight", "get")
    .mockReturnValue(960);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );

  const syncListeners = new Set<() => void>();
  const offsets: number[] = [];
  vi.spyOn(rpc, "call").mockImplementation(async (_, params) => {
    const { target } = params as { target: { offset: number } };
    offsets.push(target.offset);
    return { type: "view", payload: { kind: "work", entries: [], chat: {} } };
  });

  const view = render(
    <ThreadViewport.Provider
      value={{
        scroller: () => root,
        content: () => null,
        atBottom: () => true,
        adjust: () => {},
        subscribeSyncScroll: (listener) => {
          syncListeners.add(listener);
          return () => syncListeners.delete(listener);
        },
        memory: { sizes: new Map(), values: new Map() },
      }}
    >
      <HistoryWorkContent
        sessionId={info.id}
        work={{
          first_id: "sync-first",
          last_id: "sync-last",
          at_ms: 1,
          has_text: false,
          page_starts: [24, 48],
        }}
        render={(_, offset) => <div>同步页 {offset / 24 + 1}</div>}
      />
    </ThreadViewport.Provider>,
  );

  try {
    // 初始 scrollTop=0 时列表在视口外（origin=2400），尚未挂载可见页。
    expect(offsets).toEqual([]);
    // 模拟外层 TranscriptRows 在 useLayoutEffect 对齐底部后同步广播，不依赖异步 scroll 事件。
    act(() => {
      currentScrollTop = 2800;
      for (const listener of syncListeners) listener();
    });
    await view.findByText("同步页 3");
    expect(offsets).toContain(48);
  } finally {
    view.unmount();
    useTranscript.getState().drop(info.id);
    rectSpy.mockImplementation(origGetRect);
    rectSpy.mockRestore();
    offsetHeightSpy.mockRestore();
  }
});
