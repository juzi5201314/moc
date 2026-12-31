import { describe, expect, it } from "vitest";
import type {
  ContentPart,
  JobInfo,
  SessionInfo,
  SessionUpdate,
  ToolDiff,
  TranscriptChildCall,
  TranscriptEntry,
} from "@/protocol/types";
import {
  appendLocalUser,
  applyUpdate,
  attachEntryIds,
  type Block,
  createView,
  entriesToBlocks,
  historyDiffs,
  hydrateLastOutcome,
  hydrateLiveOperation,
  incompleteNoticeInfo,
  interruptLive,
  joinHistoryPages,
  mergeLocalNotes,
  type NoteBlock,
  reconcileJobBlocks,
  recoverableSwarm,
  reusedBlockIds,
  setRecoverableWork,
  startsHistoryTurn,
  syncJobsSnapshot,
  type ToolBlock,
} from "./transcript-model";
import { groupTurns } from "./turn";

const INFO: SessionInfo = {
  id: "ses_1",
  title: "测试",
  model: "m1",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/tmp/work",
  created_at_ms: 0,
  updated_at_ms: 0,
};

const DIFF: ToolDiff = {
  files: [
    {
      path: "a.txt",
      hunks: [
        {
          old_start: 1,
          new_start: 1,
          lines: [
            { kind: "delete", old_no: 1, text: "old" },
            { kind: "insert", new_no: 1, text: "new" },
          ],
        },
      ],
    },
  ],
  truncated: false,
};

describe("工具流式预览", () => {
  const preview = (id: string): SessionUpdate => ({
    type: "tool_preview",
    prompt_id: "p",
    preview_id: id,
    tool_call_id: null,
    name: "write",
    preview: { target: "a.rs", summary: "", body: "生成中", language: null, truncated: false },
  });
  it("确认身份后原位转换，正式参数与 diff 覆盖预览", () => {
    const view = createView(INFO);
    applyUpdate(view, preview("first"));
    applyUpdate(view, preview("second"));
    const firstId = view.blocks[0].id;
    applyUpdate(view, {
      type: "tool_previews_resolved",
      prompt_id: "p",
      calls: [
        { preview_id: "first", tool_call_id: "a" },
        { preview_id: "second", tool_call_id: "b" },
      ],
    });
    applyUpdate(view, {
      type: "tool_batch_started",
      prompt_id: "p",
      batch_id: "batch",
      calls: [
        { tool_call_id: "a", name: "write" },
        { tool_call_id: "b", name: "write" },
      ],
    });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p",
      tool_call_id: "a",
      name: "write",
      arguments: '{"content":"最终内容"}',
    });
    expect(view.blocks).toHaveLength(2);
    expect(view.blocks[0]).toMatchObject({
      id: firstId,
      status: "running",
      preview: undefined,
      batchId: "batch",
      arguments: '{"content":"最终内容"}',
    });
    applyUpdate(view, {
      type: "tool_finished",
      prompt_id: "p",
      tool_call_id: "a",
      name: "write",
      arguments: '{"content":"最终内容"}',
      status: "completed",
      result: { tool_call_id: "a", content: "已写入", is_error: false },
      diff: DIFF,
    });
    applyUpdate(view, {
      type: "generation_retry",
      prompt_id: "p",
      message: "重试",
      retry_in_ms: 0,
    });
    const tools = view.blocks.filter((block) => block.kind === "tool");
    expect(tools).toHaveLength(1);
    expect(tools[0]).toMatchObject({
      id: firstId,
      diff: DIFF,
      preview: undefined,
      status: "completed",
    });
  });
  it("正文与预览交错时保持位置，断线清理预览", () => {
    const view = createView(INFO);
    const text = (delta: string): SessionUpdate => ({
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta },
    });
    applyUpdate(view, text("之前"));
    applyUpdate(view, preview("draft"));
    applyUpdate(view, text("之后"));
    expect(view.blocks.map((block) => block.kind)).toEqual(["text", "tool", "text"]);
    expect(view.blocks[0]).toMatchObject({ text: "之前" });
    expect(view.blocks[2]).toMatchObject({ text: "之后" });
    applyUpdate(view, {
      type: "prompt_finished",
      prompt_id: "p",
      message: { role: "Assistant", content: [{ Text: "之前之后" }] },
      finish_reason: "Stop",
      usage: { input_tokens: 0, output_tokens: 0 },
    });
    expect(view.blocks.filter((block) => block.kind === "text").map((block) => block.text)).toEqual(
      ["之前", "之后"],
    );
    applyUpdate(view, preview("another"));
    interruptLive(view);
    expect(view.blocks.some((block) => block.kind === "tool")).toBe(false);
  });
  it("execute 计划子调用流式同步、原地升级保持 id、未计划调用插位且结束时清理未执行分支", () => {
    const view = createView(INFO);
    applyUpdate(view, {
      type: "tool_preview",
      prompt_id: "p",
      preview_id: "prev_exec",
      tool_call_id: null,
      name: "execute",
      preview: {
        target: "",
        summary: "检查两处文件",
        body: "",
        language: "javascript",
        truncated: false,
        calls: [
          {
            name: "read",
            target: "src/a.rs",
            summary: "",
            body: "",
            arguments: '{"path":"src/a.rs"}',
            complete: true,
          },
          {
            name: "edit",
            target: "src/b.rs",
            summary: "",
            body: "",
            arguments: '{"path":"src/b.rs"}',
            complete: true,
          },
        ],
      },
    });
    const exec = view.blocks[0];
    expect(exec.kind).toBe("tool");
    if (exec.kind !== "tool") return;
    expect(exec.children).toHaveLength(2);
    const readSlotId = exec.children[0].id;
    expect(exec.children[0].planned).toBe(true);
    applyUpdate(view, {
      type: "tool_previews_resolved",
      prompt_id: "p",
      calls: [{ preview_id: "prev_exec", tool_call_id: "exec_1" }],
    });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p",
      tool_call_id: "exec_1",
      name: "execute",
      arguments: '{"description":"检查两处文件","code":"..."}',
    });
    // 真实 read 到达：原地升级首个计划槽并保持 React key（id）不变
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p",
      tool_call_id: "child_read",
      parent_tool_call_id: "exec_1",
      name: "read",
      arguments: '{"path":"src/a.rs"}',
    });
    expect(exec.children).toHaveLength(2);
    expect(exec.children[0]).toMatchObject({
      id: readSlotId,
      toolCallId: "child_read",
      status: "running",
      planned: undefined,
      preview: undefined,
    });
    // 未计划的额外 grep：插在剩余计划子调用（edit）之前
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p",
      tool_call_id: "child_grep",
      parent_tool_call_id: "exec_1",
      name: "grep",
      arguments: '{"pattern":"foo"}',
    });
    expect(exec.children.map((c) => c.name)).toEqual(["read", "grep", "edit"]);
    expect(exec.children[2].planned).toBe(true);
    // execute 结束：清理未执行的计划子调用 edit
    applyUpdate(view, {
      type: "tool_finished",
      prompt_id: "p",
      tool_call_id: "exec_1",
      name: "execute",
      arguments: '{"description":"检查两处文件","code":"..."}',
      status: "completed",
      result: { tool_call_id: "exec_1", content: "ok", is_error: false },
    });
    expect(exec.children.map((c) => c.name)).toEqual(["read", "grep"]);
    expect(exec.children.every((c) => !c.planned)).toBe(true);
  });
});

describe("entriesToBlocks", () => {
  it("恢复响应与提示级结束原因，续跑输出清除旧终态，正常收尾覆盖中断", () => {
    const entries: TranscriptEntry[] = [
      { id: "u", at_ms: 0, message: { role: "User", content: [{ Text: "任务" }] } },
      {
        id: "a",
        at_ms: 1000,
        message: { role: "Assistant", content: [{ Text: "半截回答" }] },
        finish_reason: "Length",
      },
    ];
    const turn = () => groupTurns(entriesToBlocks(entries))[0];
    expect(turn().footer?.finishReason).toBe("Length");
    entries.push({
      id: "end",
      at_ms: 2000,
      message: { role: "Custom", content: [] },
      finish_reason: "Cancelled",
    });
    expect(turn().footer).toMatchObject({ finishReason: "Cancelled", atMs: 2000 });
    expect(turn().texts).toHaveLength(1);
    entries.push({
      id: "retry",
      at_ms: 3000,
      message: { role: "Assistant", content: [{ Reasoning: { Text: { text: "继续思考" } } }] },
    });
    expect(turn().footer).toBeUndefined();
    entries.push({
      id: "call",
      at_ms: 3500,
      finish_reason: "Stop",
      message: {
        role: "Assistant",
        content: [{ ToolCall: { id: "call", name: "read", arguments: "{}" } }],
      },
    });
    expect(turn().footer).toBeUndefined(); // 工具调用的 Stop 不代表提示已完成。
    entries.push({
      id: "done",
      at_ms: 4000,
      message: { role: "Assistant", content: [{ Text: "完成" }] },
      finish_reason: "Stop",
    });
    expect(turn().footer?.finishReason).toBe("Stop");
  });
  it("恢复 Responses 摘要并且不显示加密数据", () => {
    const blocks = entriesToBlocks(
      [
        {
          id: "reasoning",
          at_ms: 0,
          message: {
            role: "Assistant",
            content: [
              {
                Reasoning: {
                  Item: {
                    type: "reasoning",
                    encrypted_content: "opaque",
                    summary: [],
                    _moc_display_text: "流式摘要",
                  },
                },
              },
              {
                Reasoning: {
                  Item: {
                    type: "reasoning",
                    summary: [
                      { type: "summary_text", text: "完整摘要" },
                      { type: "summary_text", text: "第二段" },
                    ],
                  },
                },
              },
              {
                Reasoning: {
                  Item: { type: "reasoning", encrypted_content: "opaque", summary: [] },
                },
              },
            ],
          },
        },
      ],
      [],
    );
    expect(blocks.filter((block) => block.kind === "reasoning").map((block) => block.text)).toEqual(
      ["流式摘要\n\n完整摘要\n\n第二段"],
    );
  });

  const entries: TranscriptEntry[] = [
    { id: "e1", at_ms: 1, message: { role: "User", content: [{ Text: "你好" }] } },
    {
      id: "e2",
      at_ms: 2,
      message: {
        role: "Assistant",
        content: [
          { Reasoning: { Text: { text: "想一想", signature: null } } },
          { Text: "先跑代码" },
          { ToolCall: { id: "call_1", name: "execute", arguments: '{"description":"x"}' } },
        ],
      },
    },
    {
      id: "e3",
      at_ms: 3,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "call_1", content: "ok", is_error: false } }],
      },
      tool: { tool_call_id: "call_1", status: "completed", duration_ms: 42 },
    },
    {
      id: "e4",
      at_ms: 4,
      message: { role: "User", content: [{ Text: "ls output" }] },
      bash: { command: "ls", exclude_from_context: false },
    },
    {
      id: "e5",
      at_ms: 5,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: "orphan", content: "?", is_error: true } }],
      },
    },
  ];
  const childCalls: TranscriptChildCall[] = [
    {
      id: "child_1",
      parent_tool_call_id: "call_1",
      name: "read",
      arguments: "{}",
      result: "file",
      status: "completed",
      duration_ms: 5,
    },
  ];

  it("按顺序生成块并配对工具结果", () => {
    const blocks = entriesToBlocks(entries, childCalls);
    expect(blocks.map((block) => block.kind)).toEqual([
      "user",
      "reasoning",
      "text",
      "tool",
      "bash",
      "tool",
    ]);
    const tool = blocks[3] as ToolBlock;
    expect(tool.toolCallId).toBe("call_1");
    expect(tool.status).toBe("completed");
    expect(tool.result).toBe("ok");
    expect(tool.durationMs).toBe(42);
    expect(tool.children.map((child) => child.toolCallId)).toEqual(["child_1"]);
    const bash = blocks[4];
    expect(bash.kind === "bash" && bash.command).toBe("ls");
    const orphan = blocks[5] as ToolBlock;
    expect(orphan.name).toBe("Tool result");
    expect(orphan.status).toBe("error");
  });

  it("历史改动（含子调用）复原为变更记录，刷新后变更分页不丢", () => {
    const withDiff = entries.map((entry) =>
      entry.id === "e3" && entry.tool ? { ...entry, tool: { ...entry.tool, diff: DIFF } } : entry,
    );
    const blocks = entriesToBlocks(withDiff, [{ ...childCalls[0], diff: DIFF }]);
    expect(historyDiffs(blocks).map((record) => [record.toolCallId, record.atMs])).toEqual([
      ["child_1", 2],
      ["call_1", 2],
    ]);
  });

  it("轻量历史保留省略结果的统计、图片占位与补丁定位符，识别换了内容的位置型 ID", () => {
    const preview: TranscriptEntry[] = [
      {
        id: "u1",
        at_ms: 1,
        message: { role: "User", content: [{ Text: "看图" }, { ResponsePhase: "" }] },
      },
      ...entries
        .slice(1, 3)
        .map((entry) => (entry.tool ? { ...entry, tool: { ...entry.tool, diff: DIFF } } : entry)),
    ];
    const chat = {
      deferred_entries: { u1: [1], e3: [0] },
      entry_changes: { e3: [{ path: "a.txt", added: 30, removed: 1 }] },
      result_stats: { call_1: { read_lines: 120 } },
      child_groups: [
        {
          parent_tool_call_id: "call_1",
          count: 30,
          changes: [{ id: "child_9", files: [{ path: "b.txt", added: 2, removed: 0 }] }],
        },
      ],
    };
    const blocks = entriesToBlocks(preview, [], "p0-", chat);
    const user = blocks[0];
    expect(user.kind === "user" && [user.textOmitted, user.omittedImages]).toEqual([false, 1]);
    const tool = blocks.find((block): block is ToolBlock => block.kind === "tool");
    expect(tool?.resultStat?.read_lines).toBe(120);
    expect(historyDiffs(blocks).map((record) => record.historyDetail)).toEqual([
      { kind: "child_diff", parent_tool_call_id: "call_1", id: "child_9" },
      { kind: "entry_diff", id: "e3" },
    ]);
    expect(reusedBlockIds(blocks, entriesToBlocks(preview, [], "p0-", chat))).toBe(false);
    expect(reusedBlockIds(blocks, entriesToBlocks(preview.slice(1), [], "p0-", chat))).toBe(true);
  });

  it("运行时提醒不进对话流", () => {
    const withReminder: TranscriptEntry[] = [
      { id: "u1", at_ms: 1, message: { role: "User", content: [{ Text: "你好" }] } },
      {
        id: "r1",
        at_ms: 2,
        message: {
          role: "User",
          content: [{ Text: "<system-reminder>Sandbox mode: full.</system-reminder>" }],
        },
        reminder: { items: [{ key: "sandbox", digest: "abc" }] },
      },
    ];
    const blocks = entriesToBlocks(withReminder, []);
    expect(blocks.map((block) => block.kind)).toEqual(["user"]);
    const user = blocks[0];
    expect(user.kind === "user" && user.text).toBe("你好");
  });

  it("已加载的历史图片和新消息使用同一套会话编号", () => {
    const view = createView(INFO);
    view.userImageCount = 2;
    const image = (n: number) => [
      { Text: `<moc-attachment kind="image" ref="#${n}">\n…\n</moc-attachment>` },
      { Image: { source: { Url: `image-${n}` } } },
    ];
    const entry: TranscriptEntry = {
      id: "more",
      at_ms: 3,
      message: { role: "User", content: [{ Text: "比较 #1 和 #4" }, ...image(3), ...image(4)] },
    };
    appendLocalUser(view, "比较 #1 和 #4", [{ Url: "image-3" }, { Url: "image-4" }]);
    applyUpdate(view, { type: "user_message_committed", entry });
    expect(view.blocks).toMatchObject([{ kind: "user", entryId: "more", imageNumbers: [3, 4] }]);
    expect(view.userImageCount).toBe(4);
    expect(view.userImages?.[3].source).toEqual({ Url: "image-3" });
    expect(entriesToBlocks([entry], [])).toMatchObject([{ imageNumbers: [3, 4] }]);
  });
  it("批准计划的内部消息不生成用户气泡或轮次，手动发送同文仍可见", () => {
    const view = createView(INFO);
    const entries: TranscriptEntry[] = [
      {
        id: "plan",
        at_ms: 1,
        plan_execution: true,
        message: { role: "User", content: [{ Text: '<active-plan id="plan_7">…[truncated]…' }] },
      },
      {
        id: "execute",
        at_ms: 2,
        plan_execution: true,
        message: { role: "User", content: [{ Text: "Execute the approved plan." }] },
      },
      {
        id: "manual",
        at_ms: 3,
        message: { role: "User", content: [{ Text: "Execute the approved plan." }] },
      },
    ];
    for (const entry of entries) applyUpdate(view, { type: "user_message_committed", entry });
    expect(view.blocks).toMatchObject([{ kind: "user", entryId: "manual" }]);
    expect(entriesToBlocks(entries, [])).toMatchObject([{ kind: "user", entryId: "manual" }]);
    expect(entries.filter(startsHistoryTurn).map((entry) => entry.id)).toEqual(["manual"]);
  });

  it("新会话执行指令实时与回放都在工具之前显示一次", () => {
    const view = createView(INFO);
    const text = "Read the approved plan at local://plan_7.md in full, then implement it.";
    const entry: TranscriptEntry = {
      id: "start",
      at_ms: 1,
      plan_execution: true,
      plan_execution_start: true,
      message: { role: "User", content: [{ Text: text }] },
    };
    const expected = { kind: "user", entryId: entry.id, text, planExecution: true };
    applyUpdate(view, { type: "user_message_committed", entry });
    applyUpdate(view, { type: "user_message_committed", entry });
    expect(view.blocks).toMatchObject([expected]);
    expect(startsHistoryTurn(entry)).toBe(true);
    const restored = entriesToBlocks([entry, ...entries.slice(1, 3)], []);
    expect(restored[0]).toMatchObject(expected);
    expect(restored.map((block) => block.kind)).toEqual(["user", "reasoning", "text", "tool"]);
  });

  it("历史里的 exit_plan 结果复原计划卡，失败的提交不复原", () => {
    const call = (id: string): TranscriptEntry => ({
      id: `a_${id}`,
      at_ms: 1,
      message: {
        role: "Assistant",
        content: [{ ToolCall: { id, name: "exit_plan", arguments: "{}" } }],
      },
    });
    const result = (id: string, content: string, isError: boolean): TranscriptEntry => ({
      id: `t_${id}`,
      at_ms: 2,
      message: {
        role: "Tool",
        content: [{ ToolResult: { tool_call_id: id, content, is_error: isError } }],
      },
    });
    const blocks = entriesToBlocks(
      [
        call("ok"),
        result("ok", "Plan plan_7 (v2) is ready for review at local://plan_7.md.", false),
        call("bad"),
        result("bad", "no plan draft to submit", true),
      ],
      [],
    );
    expect(blocks.map((block) => block.kind)).toEqual(["tool", "plan", "tool"]);
    expect(blocks[1]).toMatchObject({ planId: "plan_7", version: 2, path: "local://plan_7.md" });
  });
});

describe("applyUpdate", () => {
  it("静默重连撤销未提交的正文和思考，不显示重试状态或丢弃历史", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    const history = [...view.blocks];
    for (const type of ["reasoning", "text"] as const) {
      applyUpdate(view, {
        type: "assistant_delta",
        prompt_id: "p",
        delta: { type, delta: "片段" },
      });
    }
    expect(view.blocks.length).toBeGreaterThan(history.length);
    applyUpdate(view, { type: "generation_discarded", prompt_id: "p" });
    expect(view.blocks).toEqual(history);
    expect(view.live?.retryWait).toBeUndefined();
    expect(view.live?.generationBlockIds).toEqual([]);
  });
  it("内部等待不建块；并行操作不会替主响应提交草稿，重试时保留真实操作", () => {
    const view = createView(INFO);
    const start = { type: "fusion_wait", prompt_id: "p", agent_id: "child" } as const;
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "fusion:a+b", at_ms: 0 });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    applyUpdate(view, start);
    applyUpdate(view, { ...start, agent_id: null });
    expect(view.blocks).toHaveLength(0);
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta: "尚未提交" },
    });
    applyUpdate(view, {
      type: "guard_notice",
      prompt_id: "p",
      message: "对端重试中",
      transient: true,
      terminal: false,
    });
    expect(view.hasTransientNotice).toBe(true);
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p",
      tool_call_id: "work/ses_1/call",
      name: "read",
      arguments: '{"path":"test.txt"}',
    });
    expect(view.hasTransientNotice).toBe(false);
    expect(view.blocks.filter((b) => b.kind === "status" && b.transient)).toHaveLength(0);
    expect(view.live?.generationCommitted).toBe(false);
    applyUpdate(view, start);
    applyUpdate(view, { type: "generation_retry", prompt_id: "p", message: "重试中" });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    expect(view.blocks).toMatchObject([{ kind: "tool", name: "read", status: "running" }]);
    expect(JSON.stringify(view.live)).not.toContain("child");
    expect(view.fusionPending).toBe(false);
    applyUpdate(view, { type: "fusion_pending_changed", pending: true });
    expect(view.fusionPending).toBe(true);
    applyUpdate(view, { type: "fusion_pending_changed", pending: false });
    expect(view.fusionPending).toBe(false);
  });
  it("工具执行后请求重试，取消、成功和耗尽失败均保留已提交正文与思考且不重复", () => {
    const cases: [boolean, "error" | "tool" | "cancel" | "success"][] = [
      [false, "error"],
      [true, "error"],
      [false, "tool"],
      [true, "cancel"],
      [true, "success"],
    ];
    for (const [retry, outcome] of cases) {
      const view = createView(INFO);
      applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
      applyUpdate(view, { type: "generation_started", prompt_id: "p" });
      applyUpdate(view, {
        type: "assistant_delta",
        prompt_id: "p",
        delta: { type: "reasoning", delta: "已完成分析" },
      });
      applyUpdate(view, {
        type: "assistant_delta",
        prompt_id: "p",
        delta: { type: "text", delta: "先检查文件" },
      });
      applyUpdate(view, {
        type: "tool_started",
        prompt_id: "p",
        tool_call_id: "read",
        name: "read",
        arguments: '{"path":"test.txt"}',
      });
      applyUpdate(view, {
        type: "tool_finished",
        prompt_id: "p",
        tool_call_id: "read",
        name: "read",
        arguments: '{"path":"test.txt"}',
        status: "completed",
        result: { tool_call_id: "read", content: "文件内容", is_error: false },
      });
      const contents = () =>
        view.blocks.flatMap((block) =>
          block.kind === "text" || block.kind === "reasoning" ? [block.text] : [],
        );
      if (retry) {
        for (let attempt = 2; attempt <= 3; attempt++) {
          applyUpdate(view, {
            type: "generation_retry",
            prompt_id: "p",
            message: `连接失败 ${attempt}/3`,
            retry_in_ms: 1000,
          });
          expect(contents()).toEqual(["已完成分析", "先检查文件"]);
        }
      }
      if (outcome === "success") {
        applyUpdate(view, { type: "generation_started", prompt_id: "p" });
        applyUpdate(view, {
          type: "assistant_delta",
          prompt_id: "p",
          delta: { type: "text", delta: "检查完成" },
        });
      }
      const content: ContentPart[] =
        outcome === "cancel" || outcome === "tool"
          ? [
              { Reasoning: { Text: { text: "已完成分析", signature: null } } },
              { Text: "先检查文件" },
            ]
          : outcome === "success"
            ? [{ Text: "检查完成" }]
            : [];
      applyUpdate(view, {
        type: "prompt_finished",
        prompt_id: "p",
        message: { role: "Assistant", content },
        finish_reason:
          outcome === "success"
            ? "Stop"
            : outcome === "cancel"
              ? "Cancelled"
              : outcome === "tool"
                ? "ToolCalls"
                : { Other: "error" },
        usage: { input_tokens: 0, output_tokens: 0 },
      });
      expect(contents()).toEqual(
        outcome === "success"
          ? ["已完成分析", "先检查文件", "检查完成"]
          : ["已完成分析", "先检查文件"],
      );
      expect(view.blocks.some((block) => block.kind === "status" && block.retryWait)).toBe(false);
      expect(view.running).toBe(false);
      expect(view.live).toBeNull();
      expect(view.blocks.find((block) => block.kind === "tool")).toMatchObject({
        status: "completed",
      });
    }
  });
  it("加载更早历史后增量仍追加到原活动块", () => {
    const view = createView(INFO);
    const delta = (text: string): SessionUpdate => ({
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta: text },
    });
    applyUpdate(view, delta("开始"), 1);
    const id = view.live?.textId;
    view.blocks.unshift({ kind: "text", id: "older", text: "旧历史" });
    applyUpdate(view, delta("继续"), 2);
    expect(view.blocks).toMatchObject([
      { id: "older", text: "旧历史" },
      { id, text: "开始继续" },
    ]);
  });

  it("手动 !命令的 tool_finished 回填 bash 块（优先着色原文），不产生重复行", () => {
    const view = createView(INFO);
    applyUpdate(view, {
      type: "bash_started",
      tool_call_id: "bash_1",
      command: { command: "ls -la", exclude_from_context: false },
    });
    applyUpdate(view, {
      type: "tool_finished",
      prompt_id: "bash_1",
      tool_call_id: "bash_1",
      name: "bash",
      arguments: '{"command":"ls -la","exclude_from_context":false}',
      status: "completed",
      result: { tool_call_id: "bash_1", content: "total 8", is_error: false },
      display: "\u001b[1mtotal 8\u001b[0m",
      duration_ms: 5,
    });
    expect(view.blocks.map((block) => block.kind)).toEqual(["bash"]);
    const bash = view.blocks[0];
    expect(bash.kind === "bash" && bash.command).toBe("ls -la");
    expect(bash.kind === "bash" && bash.output).toBe("\u001b[1mtotal 8\u001b[0m");
    expect(bash.kind === "bash" && bash.isError).toBe(false);
  });

  it("任务事件更新 Bash 卡片、实时尾部和最终耗时", () => {
    const view = createView(INFO);
    const job: JobInfo = {
      job_id: "job_1",
      command: "cargo build",
      tool_call_id: "bash_1",
      status: "running",
      lifecycle: "monitored",
      origin: "foreground",
      stalled: false,
      output_elided: false,
      started_at_ms: 1_000,
      log_uri: "artifact://jobs/job_1.log",
    };
    applyUpdate(view, {
      type: "bash_started",
      tool_call_id: "bash_1",
      command: { command: "cargo build", exclude_from_context: false },
    });
    applyUpdate(view, { type: "job_started", job }, 1_000);
    applyUpdate(view, {
      type: "job_output",
      job_id: "job_1",
      tool_call_id: "bash_1",
      tail: "Compiling moc",
    });
    const finished: JobInfo = { ...job, status: "exited", exit_code: 0, duration_ms: 2_500 };
    applyUpdate(view, { type: "job_finished", job: finished }, 3_500);
    const bash = view.blocks[0];
    expect(bash.kind === "bash" && bash.job?.status).toBe("exited");
    expect(bash.kind === "bash" && bash.liveOutput).toBe("Compiling moc");
    expect(bash.kind === "bash" && bash.durationMs).toBe(2_500);
    expect(view.jobs.job_1).toEqual(finished);
    // 前台任务结束不推「后台任务结束」状态条——结果已随工具卡片落地。
    expect(view.blocks.some((block) => block.kind === "status")).toBe(false);
  });

  it("后台完成与模型通知合并，内部原文不进入展示模型", () => {
    const view = createView(INFO);
    const job: JobInfo = {
      job_id: "job_1",
      command: "cargo build",
      tool_call_id: "bash_1",
      status: "running",
      lifecycle: "monitored",
      origin: "auto_background",
      stalled: false,
      output_elided: false,
      started_at_ms: 1_000,
      log_uri: "artifact://jobs/job_1.log",
    };
    applyUpdate(view, {
      type: "bash_started",
      tool_call_id: "bash_1",
      command: { command: "cargo build", exclude_from_context: false },
    });
    applyUpdate(view, { type: "job_started", job }, 1_000);
    applyUpdate(view, {
      type: "job_finished",
      job: { ...job, status: "exited", exit_code: 0, duration_ms: 2_500 },
    });
    applyUpdate(view, {
      type: "job_notified",
      entry_id: "notice-1",
      at_ms: 3_500,
      job: { ...job, status: "exited", exit_code: 0, duration_ms: 2_500 },
      body: "<system-reminder>内部通知原文与 ANSI 日志</system-reminder>",
    });
    expect(view.blocks.filter((block) => block.kind === "job-notice")).toHaveLength(1);
    expect(view.blocks.some((block) => block.kind === "status")).toBe(false);
    expect(JSON.stringify(view.blocks)).not.toContain("内部通知原文");
    expect(view.blocks[0]).toMatchObject({ job: { status: "exited" }, isError: false });
  });

  it("停滞通知送达不会覆盖已完成任务，停止不标成失败", () => {
    const view = createView(INFO);
    const job: JobInfo = {
      job_id: "job_1",
      command: "pnpm dev",
      description: "启动预览",
      tool_call_id: "bash_1",
      status: "running",
      lifecycle: "persistent",
      origin: "explicit",
      stalled: true,
      output_elided: false,
      started_at_ms: 1_000,
      log_uri: "artifact://jobs/job_1.log",
    };
    applyUpdate(view, {
      type: "bash_started",
      tool_call_id: "bash_1",
      command: { command: job.command, exclude_from_context: false },
    });
    applyUpdate(view, { type: "job_updated", job });
    applyUpdate(view, { type: "job_finished", job: { ...job, stalled: false, status: "killed" } });
    // 迟到的 tool_finished 不能把已停止的任务覆写回 error。
    applyUpdate(view, {
      type: "tool_finished",
      prompt_id: "p1",
      tool_call_id: "bash_1",
      name: "bash",
      arguments: JSON.stringify({ command: job.command }),
      status: "error",
      result: { tool_call_id: "bash_1", content: "killed", is_error: true, images: [] },
      duration_ms: 50,
    });
    applyUpdate(view, {
      type: "job_notified",
      entry_id: "stalled",
      at_ms: 2_000,
      job,
      body: "旧通知",
    });
    expect(view.blocks.filter((block) => block.kind === "job-notice")).toMatchObject([
      { job: { status: "killed", stalled: false } },
    ]);
    expect(view.blocks[0]).toMatchObject({ isError: false, job: { status: "killed" } });
    // 分页外早已结束的历史失败任务经 syncJobsSnapshot 回填时，不尾插进当前页最新轮次。
    syncJobsSnapshot(view, [
      { ...job, stalled: false, status: "killed" },
      { ...job, job_id: "job_older", tool_call_id: "bash_older", status: "timed_out" },
    ]);
    expect(
      view.blocks.some((block) => block.kind === "job-notice" && block.job.job_id === "job_older"),
    ).toBe(false);
    expect(view.jobs.job_older?.status).toBe("timed_out");
  });

  it("历史通知按任务合并并回填原工具状态，跨页仍保持一致", () => {
    const job: JobInfo = {
      job_id: "job_1",
      command: "pnpm test",
      tool_call_id: "bash_1",
      status: "running",
      lifecycle: "monitored",
      origin: "auto_background",
      stalled: true,
      output_elided: false,
      started_at_ms: 1_000,
      log_uri: "artifact://jobs/job_1.log",
    };
    const entries: TranscriptEntry[] = [
      {
        id: "call",
        at_ms: 1_000,
        message: {
          role: "Assistant",
          content: [{ ToolCall: { id: "bash_1", name: "bash", arguments: "{}" } }],
        },
      },
      {
        id: "stalled",
        at_ms: 2_000,
        job_notice: job,
        message: { role: "Custom", content: [{ Text: "内部停滞通知" }] },
      },
      { id: "followup", at_ms: 2_500, message: { role: "User", content: [{ Text: "继续检查" }] } },
      {
        id: "done",
        at_ms: 3_000,
        job_notice: { ...job, status: "exited", exit_code: 0, stalled: false },
        message: { role: "Custom", content: [{ Text: "内部完成通知" }] },
      },
    ];
    const blocks = entriesToBlocks(entries);
    expect(blocks.filter((block) => block.kind === "job-notice")).toHaveLength(1);
    expect(blocks[0]).toMatchObject({ status: "completed", isError: false, job: { exit_code: 0 } });
    expect(blocks.map((block) => block.kind)).toEqual(["tool", "job-notice", "user"]);
    expect(blocks[1]).toMatchObject({ entryId: "done", atMs: 2_000 });
    expect(JSON.stringify(blocks)).not.toContain("内部");
    const paged = reconcileJobBlocks([
      ...entriesToBlocks(entries.slice(0, 2), [], "older-"),
      ...entriesToBlocks(entries.slice(2), [], "newer-"),
    ]);
    expect(paged.filter((block) => block.kind === "job-notice")).toHaveLength(1);
    expect(paged[0]).toMatchObject({ status: "completed", job: { stalled: false } });
    expect(paged.map((block) => block.kind)).toEqual(["tool", "job-notice", "user"]);
    const newer = entriesToBlocks(entries.slice(2), [], "newer-");
    for (const block of newer) Object.freeze(block);
    const joined = joinHistoryPages(entriesToBlocks(entries.slice(0, 2), [], "older-"), newer);
    expect(joined).toEqual(paged);
    expect(joined[2]).toBe(newer[0]);
    const manual = entriesToBlocks([
      {
        id: "manual",
        at_ms: 1_000,
        bash: { command: "pnpm test", exclude_from_context: false },
        tool: { tool_call_id: "bash_1", status: "completed" },
        message: { role: "User", content: [{ Text: "已转入后台" }] },
      },
      ...entries.slice(1),
    ]);
    expect(manual[0]).toMatchObject({ kind: "bash", toolCallId: "bash_1", job: { exit_code: 0 } });

    // monitored 非零退出与信号终止不标 isError，persistent 即使 exit 0 也标 error，手动 !cmd 取消保留 cancelled。
    const semanticView = createView(INFO);
    applyUpdate(semanticView, {
      type: "tool_started",
      prompt_id: "p1",
      tool_call_id: "m_exit",
      name: "bash",
      arguments: '{"command":"rg foo"}',
    });
    applyUpdate(semanticView, {
      type: "job_finished",
      job: {
        ...job,
        job_id: "job_m_exit",
        tool_call_id: "m_exit",
        status: "exited",
        exit_code: 1,
        stalled: false,
      },
    });
    applyUpdate(semanticView, {
      type: "tool_started",
      prompt_id: "p1",
      tool_call_id: "p_exit0",
      name: "bash",
      arguments: '{"command":"pnpm dev"}',
    });
    applyUpdate(semanticView, {
      type: "job_finished",
      job: {
        ...job,
        job_id: "job_p_exit0",
        tool_call_id: "p_exit0",
        lifecycle: "persistent",
        status: "exited",
        exit_code: 0,
        stalled: false,
      },
    });
    applyUpdate(semanticView, {
      type: "bash_started",
      tool_call_id: "manual_cancel",
      command: { command: "sleep 30", exclude_from_context: false },
    });
    applyUpdate(semanticView, {
      type: "tool_finished",
      prompt_id: "",
      tool_call_id: "manual_cancel",
      name: "bash",
      arguments: '{"command":"sleep 30"}',
      status: "cancelled",
      result: {
        tool_call_id: "manual_cancel",
        content: "\n[Command cancelled]",
        is_error: true,
        images: [],
      },
      duration_ms: 42,
    });
    expect(
      semanticView.blocks.find((block) => block.kind === "tool" && block.toolCallId === "m_exit"),
    ).toMatchObject({
      kind: "tool",
      status: "completed",
      isError: false,
    });
    expect(
      semanticView.blocks.find((block) => block.kind === "tool" && block.toolCallId === "p_exit0"),
    ).toMatchObject({
      kind: "tool",
      status: "error",
      isError: true,
    });
    expect(
      semanticView.blocks.find(
        (block) => block.kind === "bash" && block.toolCallId === "manual_cancel",
      ),
    ).toMatchObject({
      kind: "bash",
      status: "cancelled",
      isError: false,
    });
    const manualRestored = entriesToBlocks([
      {
        id: "m_cancel",
        at_ms: 1_000,
        bash: { command: "sleep 30", exclude_from_context: false },
        tool: { tool_call_id: "manual_cancel", status: "cancelled", duration_ms: 42 },
        message: { role: "User", content: [{ Text: "\n[Command cancelled]" }] },
      },
    ]);
    expect(manualRestored[0]).toMatchObject({
      kind: "bash",
      status: "cancelled",
      isError: false,
    });
  });

  it("流式两段生成，最后一段以 message 为准", () => {
    const view = createView(INFO);
    const updates: SessionUpdate[] = [
      { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 0 },
      { type: "generation_started", prompt_id: "p1" },
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "reasoning", delta: "思考" } },
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "第一段" } },
      {
        type: "tool_started",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "edit",
        arguments: "{}",
      },
      {
        type: "tool_finished",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "edit",
        arguments: "{}",
        status: "completed",
        result: { tool_call_id: "c1", content: "done", is_error: false },
        duration_ms: 10,
        diff: DIFF,
      },
      { type: "generation_started", prompt_id: "p1" },
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "第二段草稿" } },
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: { role: "Assistant", content: [{ Text: "第二段定稿" }] },
        finish_reason: "Stop",
        usage: {
          input_tokens: 1,
          output_tokens: 1,
          total_tokens: 2,
          cached_input_tokens: null,
          cache_creation_input_tokens: null,
          reasoning_tokens: null,
        },
      },
    ];
    for (const [index, update] of updates.entries()) applyUpdate(view, update, 1000 + index * 100);

    const texts = view.blocks.flatMap((block) => (block.kind === "text" ? [block.text] : []));
    expect(texts).toEqual(["第一段", "第二段定稿"]);
    expect(view.blocks.some((block) => block.kind === "reasoning" && block.text === "思考")).toBe(
      true,
    );
    const tool = view.blocks.find((block) => block.kind === "tool") as ToolBlock;
    expect(tool.status).toBe("completed");
    expect(tool.diff).toEqual(DIFF);
    expect(view.diffs).toHaveLength(1);
    expect(view.running).toBe(false);
    expect(view.live).toBeNull();
    expect(view.blocks.at(-1)?.kind).toBe("footer");
  });

  it("未知类型不改变状态", () => {
    const view = createView(INFO);
    const before = JSON.stringify(view);
    applyUpdate(view, { type: "future_thing" } as unknown as SessionUpdate);
    expect(JSON.stringify(view)).toBe(before);
  });

  it("回退失败生成时保留历史已提交内容", () => {
    const view = createView(INFO);
    const usage = {
      input_tokens: 1,
      output_tokens: 1,
      total_tokens: 2,
      cached_input_tokens: null,
      cache_creation_input_tokens: null,
      reasoning_tokens: null,
    };
    applyUpdate(view, { type: "prompt_started", prompt_id: "p0", model: "m1", at_ms: 0 }, 0);
    applyUpdate(view, { type: "generation_started", prompt_id: "p0" }, 1);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p0", delta: { type: "text", delta: "历史" } },
      2,
    );
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p0",
        message: { role: "Assistant", content: [{ Text: "历史" }] },
        finish_reason: "Stop",
        usage,
      },
      3,
    );

    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 4 }, 4);
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" }, 5);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "半截" } },
      6,
    );
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: { role: "Assistant", content: [{ Text: "半截" }] },
        finish_reason: "Cancelled",
        usage,
      },
      7,
    );
    applyUpdate(
      view,
      { type: "guard_notice", prompt_id: "p1", message: "保护机制中止", terminal: true },
      8,
    );
    applyUpdate(view, { type: "prompt_rewound", replayed_tools: false }, 9);

    expect(view.blocks.flatMap((block) => (block.kind === "text" ? [block.text] : []))).toEqual([
      "历史",
    ]);
    expect(view.blocks.filter((block) => block.kind === "footer")).toHaveLength(1);
    expect(view.blocks.some((block) => block.kind === "status")).toBe(false);
    expect(view.live).toBeNull();
    expect(view.running).toBe(false);
  });

  it("重放工具时保留已提交正文但移除失败工具与尾栏", () => {
    const view = createView(INFO);
    const usage = {
      input_tokens: 1,
      output_tokens: 1,
      total_tokens: 2,
      cached_input_tokens: null,
      cache_creation_input_tokens: null,
      reasoning_tokens: null,
    };
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 0 }, 0);
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" }, 1);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "正文" } },
      2,
    );
    applyUpdate(
      view,
      {
        type: "tool_started",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "read",
        arguments: "{}",
      },
      3,
    );
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: {
          role: "Assistant",
          content: [{ Text: "正文" }, { ToolCall: { id: "c1", name: "read", arguments: "{}" } }],
        },
        finish_reason: "Cancelled",
        usage,
      },
      4,
    );
    applyUpdate(view, { type: "prompt_rewound", replayed_tools: true }, 5);

    expect(view.blocks.flatMap((block) => (block.kind === "text" ? [block.text] : []))).toEqual([
      "正文",
    ]);
    expect(view.blocks.some((block) => block.kind === "tool")).toBe(false);
    expect(view.blocks.some((block) => block.kind === "footer")).toBe(false);
  });

  it("只重放混合批次的待执行项，保留同批结果、差异和已提交的子调用", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m1", at_ms: 0 });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    for (const [id, status, content] of [
      ["done", "completed", "已写入"],
      ["denied", "denied", "已拒绝"],
      ["unknown", "cancelled", "E_OUTCOME_UNKNOWN"],
      ["script", "cancelled", "等待恢复"],
      ["script:0", "completed", "子调用结果"],
    ] as const) {
      applyUpdate(view, {
        type: "tool_finished",
        prompt_id: "p",
        tool_call_id: id,
        parent_tool_call_id: id === "script:0" ? "script" : undefined,
        name: id === "script" ? "execute" : "write",
        arguments: "{}",
        status,
        result: { tool_call_id: id, content, is_error: status !== "completed" },
        diff: id === "done" ? DIFF : undefined,
      });
    }
    applyUpdate(view, {
      type: "prompt_finished",
      prompt_id: "p",
      message: { role: "Assistant", content: [] },
      finish_reason: "Cancelled",
      usage: { input_tokens: 0, output_tokens: 0 },
    });
    applyUpdate(view, { type: "prompt_rewound", replayed_tools: true });
    applyUpdate(view, { type: "prompt_started", prompt_id: "r", model: "m1", at_ms: 1 });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "r",
      tool_call_id: "script",
      name: "execute",
      arguments: "{}",
    });
    expect(view.blocks).toMatchObject([
      { status: "completed", result: "已写入" },
      { status: "denied", result: "已拒绝" },
      { status: "cancelled", result: "E_OUTCOME_UNKNOWN" },
      {
        status: "running",
        result: undefined,
        isError: false,
        children: [{ result: "子调用结果" }],
      },
    ]);
    expect(view.diffs.map((diff) => diff.toolCallId)).toEqual(["done"]);

    applyUpdate(view, { type: "generation_started", prompt_id: "r" });
    applyUpdate(view, {
      type: "tool_batch_started",
      prompt_id: "r",
      batch_id: "new",
      calls: [{ tool_call_id: "unknown", name: "read" }],
    });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "r",
      tool_call_id: "unknown",
      name: "read",
      arguments: "{}",
    });
    expect(view.blocks[2]).toMatchObject({ status: "cancelled", result: "E_OUTCOME_UNKNOWN" });
    expect(view.blocks[2]).not.toMatchObject({ batchId: "new" });
    expect(view.blocks.at(-1)).toMatchObject({ name: "read", status: "running", batchId: "new" });

    const attached = createView(INFO);
    attached.blocks = view.blocks.slice(0, 3);
    hydrateLiveOperation(attached, {
      kind: "prompt",
      operation_id: "op",
      phase: "running",
      started_at_ms: 2,
      active_tools: [{ tool_call_id: "unknown", name: "read", arguments: "{}", status: "running" }],
    });
    expect(attached.blocks[2]).toMatchObject({ status: "cancelled", result: "E_OUTCOME_UNKNOWN" });
    expect(attached.blocks.at(-1)).toMatchObject({ name: "read", status: "running" });
  });

  it("只回退同一 prompt 的最后 generation", () => {
    const view = createView(INFO);
    const usage = {
      input_tokens: 1,
      output_tokens: 1,
      total_tokens: 2,
      cached_input_tokens: null,
      cache_creation_input_tokens: null,
      reasoning_tokens: null,
    };
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 0 }, 0);
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" }, 1);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "前一轮" } },
      2,
    );
    applyUpdate(
      view,
      {
        type: "tool_started",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "read",
        arguments: "{}",
      },
      3,
    );
    applyUpdate(
      view,
      {
        type: "tool_finished",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "read",
        arguments: "{}",
        status: "completed",
        result: { tool_call_id: "c1", content: "ok", is_error: false },
      },
      4,
    );
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" }, 5);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "失败尾巴" } },
      6,
    );
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: { role: "Assistant", content: [{ Text: "失败尾巴" }] },
        finish_reason: "Cancelled",
        usage,
      },
      7,
    );
    applyUpdate(view, { type: "prompt_rewound", replayed_tools: false }, 8);

    expect(view.blocks.flatMap((block) => (block.kind === "text" ? [block.text] : []))).toEqual([
      "前一轮",
    ]);
    const tool = view.blocks.find((block) => block.kind === "tool") as ToolBlock;
    expect(tool?.toolCallId).toBe("c1");
    expect(tool?.status).toBe("completed");
  });
  it("自动重试只丢弃当前草稿并保持运行状态", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m1", at_ms: 0 });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta: "已完成" },
    });
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "reasoning", delta: "失败思考" },
    });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta: "失败正文" },
    });
    applyUpdate(view, { type: "generation_retry", prompt_id: "p", message: "等待重试" });
    expect(view.running).toBe(true);
    expect(
      view.blocks.flatMap((block) =>
        block.kind === "text" || block.kind === "reasoning" ? [block.text] : [],
      ),
    ).toEqual(["已完成"]);
    applyUpdate(view, { type: "generation_started", prompt_id: "p" });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      delta: { type: "text", delta: "新正文" },
    });
    expect(view.blocks.flatMap((block) => (block.kind === "text" ? [block.text] : []))).toEqual([
      "已完成",
      "新正文",
    ]);
  });

  it("重试提示更新同一块，结束、断线及回退均清理临时提示而不删除其他警告", () => {
    const endings: (SessionUpdate | null)[] = [
      { type: "generation_started", prompt_id: "p" },
      {
        type: "prompt_finished",
        prompt_id: "p",
        message: { role: "Assistant", content: [] },
        finish_reason: "Stop",
        usage: { input_tokens: 0, output_tokens: 0 },
      },
      {
        type: "prompt_finished",
        prompt_id: "p",
        message: { role: "Assistant", content: [] },
        finish_reason: "Cancelled",
        usage: { input_tokens: 0, output_tokens: 0 },
      },
      { type: "guard_notice", prompt_id: "p", message: "终止", terminal: true },
      { type: "prompt_rewound", replayed_tools: false },
      null,
    ];
    for (const ending of endings) {
      const view = createView(INFO);
      applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 }, 0);
      applyUpdate(
        view,
        { type: "guard_notice", prompt_id: "p", message: "保留其他警告", terminal: false },
        0,
      );
      let id: string | undefined;
      for (let attempt = 2; attempt <= 8; attempt++) {
        applyUpdate(
          view,
          { type: "generation_retry", prompt_id: "p", message: `${attempt}/10`, retry_in_ms: 2000 },
          attempt * 1000,
        );
        const notices = view.blocks.filter((block) => block.kind === "status" && block.retryWait);
        expect(notices).toHaveLength(1);
        id ??= notices[0].id;
        expect(notices[0]).toMatchObject({
          id,
          text: `${attempt}/10`,
          retryWait: { promptId: "p", startedAt: attempt * 1000, deadline: attempt * 1000 + 2000 },
        });
      }
      if (ending) applyUpdate(view, ending, 10000);
      else interruptLive(view);
      expect(view.blocks.some((block) => block.kind === "status" && block.retryWait)).toBe(false);
      expect(
        view.blocks.some((block) => block.kind === "status" && block.text === "保留其他警告"),
      ).toBe(true);
    }
  });

  it("tool_preview 不丢失本轮思考 token，历史回放还原思考耗时/token、bash 排除标记与 IRC 投递状态", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 }, 1000);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p", delta: { type: "reasoning", delta: "先看代码" } },
      1000,
    );
    applyUpdate(
      view,
      {
        type: "tool_preview",
        prompt_id: "p",
        preview_id: "pv1",
        tool_call_id: null,
        name: "read",
        preview: { target: "a.rs", summary: "", body: "", language: null, truncated: false },
      },
      2500,
    );
    applyUpdate(
      view,
      {
        type: "assistant_delta",
        prompt_id: "p",
        delta: {
          type: "usage",
          usage: { input_tokens: 10, output_tokens: 20, reasoning_tokens: 345 },
        },
      },
      2600,
    );
    const reasoning = view.blocks.find((block) => block.kind === "reasoning");
    expect(reasoning).toMatchObject({ durationMs: 1500, tokens: 345 });

    // 新一轮生成不再把 usage 回填到旧思考块
    applyUpdate(view, { type: "generation_started", prompt_id: "p" }, 3000);
    applyUpdate(
      view,
      {
        type: "assistant_delta",
        prompt_id: "p",
        delta: {
          type: "usage",
          usage: { input_tokens: 10, output_tokens: 20, reasoning_tokens: 999 },
        },
      },
      3100,
    );
    expect(reasoning).toMatchObject({ tokens: 345 });

    const restored = entriesToBlocks([
      {
        id: "e1",
        at_ms: 100,
        message: { role: "User", content: [{ Text: "out" }] },
        bash: { command: "ls", exclude_from_context: true },
        tool: { tool_call_id: "b1", status: "error", duration_ms: 161 },
      },
      {
        id: "e2",
        at_ms: 200,
        message: { role: "Custom", content: [{ Text: "msg" }] },
        agent: { from_id: "a1", from_title: "Scout", delivery: "woken" },
      },
      {
        id: "e3",
        at_ms: 300,
        message: {
          role: "Assistant",
          content: [{ Reasoning: { Text: { text: "思考" } } }, { Text: "结论" }],
        },
        response: { model: "p/m", reasoning_duration_ms: 2400, reasoning_tokens: 512 },
      },
    ]);
    expect(restored[0]).toMatchObject({
      kind: "bash",
      excludeFromContext: true,
      isError: true,
      durationMs: 161,
    });
    expect(restored[1]).toMatchObject({ kind: "agent-message", from: "Scout", delivery: "woken" });
    expect(restored[2]).toMatchObject({ kind: "reasoning", durationMs: 2400, tokens: 512 });

    // 同一次响应里连续多个不同 block_id 的思考段应合并为一块，累计完整耗时并归属整次响应的 token；
    // 流式、快照、assistant_response_committed 回填、prompt_finished 与历史回放保持一致。
    const multi = createView(INFO);
    applyUpdate(multi, { type: "prompt_started", prompt_id: "p2", model: "m", at_ms: 0 }, 1000);
    applyUpdate(
      multi,
      {
        type: "assistant_delta",
        prompt_id: "p2",
        block_id: "resp:reasoning:0",
        delta: { type: "reasoning", delta: "**Step 1**" },
      },
      1000,
    );
    applyUpdate(
      multi,
      {
        type: "assistant_delta",
        prompt_id: "p2",
        block_id: "resp:reasoning:1",
        delta: { type: "reasoning", delta: "**Step 2**" },
      },
      2500,
    );
    applyUpdate(
      multi,
      {
        type: "tool_preview",
        prompt_id: "p2",
        preview_id: "pv2",
        tool_call_id: null,
        name: "read",
        preview: { target: "fetch.ts", summary: "", body: "", language: null, truncated: false },
      },
      4200,
    );
    applyUpdate(
      multi,
      {
        type: "assistant_response_committed",
        prompt_id: "p2",
        entry: {
          id: "e4",
          at_ms: 4200,
          message: {
            role: "Assistant",
            content: [
              { Reasoning: { Text: { text: "**Step 1**" } } },
              { Reasoning: { Text: { text: "**Step 2**" } } },
            ],
          },
          response: {
            model: "m",
            block_ids: ["resp:reasoning:0", "resp:reasoning:1"],
            reasoning_duration_ms: 3200,
            reasoning_tokens: 3213,
          },
        },
      },
      4250,
    );
    expect(multi.blocks.filter((block) => block.kind === "reasoning")).toMatchObject([
      {
        sourceId: "resp:reasoning:0",
        text: "**Step 1**\n\n**Step 2**",
        durationMs: 3200,
        tokens: 3213,
      },
    ]);

    const snapshot = createView(INFO);
    hydrateLiveOperation(
      snapshot,
      {
        operation_id: "op",
        kind: "prompt",
        phase: "running",
        prompt_id: "p2",
        started_at_ms: 1000,
        reasoning_started_at_ms: 1000,
        pending_blocks: [
          {
            id: "resp:reasoning:0",
            sequence: 1,
            delta: { type: "reasoning", delta: "**Step 1**" },
          },
          {
            id: "resp:reasoning:1",
            sequence: 2,
            delta: { type: "reasoning", delta: "**Step 2**" },
          },
        ],
        active_tools: [],
      },
      2500,
    );
    const snapshotReasoning = snapshot.blocks.filter((block) => block.kind === "reasoning");
    expect(snapshotReasoning).toMatchObject([
      {
        sourceId: "resp:reasoning:0",
        text: "**Step 1**\n\n**Step 2**",
        startedAt: 1000,
      },
    ]);
    expect(snapshotReasoning[0].durationMs).toBeUndefined();

    const historyMulti = entriesToBlocks([
      {
        id: "e5",
        at_ms: 4200,
        message: {
          role: "Assistant",
          content: [
            { Reasoning: { Text: { text: "**Step 1**" } } },
            { Reasoning: { ThoughtSignature: { signature: "sig" } } },
            { Reasoning: { Text: { text: "**Step 2**" } } },
            { Text: "中间说明" },
            { Reasoning: { Text: { text: "**Step 3**" } } },
          ],
        },
        response: {
          model: "m",
          block_ids: [
            "resp:reasoning:0",
            null,
            "resp:reasoning:1",
            "resp:text:2",
            "resp:reasoning:3",
          ],
          reasoning_duration_ms: 3200,
          reasoning_tokens: 3213,
        },
      },
    ]);
    expect(historyMulti.filter((block) => block.kind === "reasoning")).toMatchObject([
      { sourceId: "resp:reasoning:0", text: "**Step 1**\n\n**Step 2**" },
      { sourceId: "resp:reasoning:3", text: "**Step 3**", durationMs: 3200, tokens: 3213 },
    ]);
  });

  it("瞬态慢请求提醒原地更新并在输出/重试时自动清除，同回合重试清理旧终态错误", () => {
    const view = createView(INFO);
    view.blocks = [{ kind: "user", id: "u1", text: "你好", images: [], atMs: 0 }];
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m", at_ms: 1 }, 1);
    applyUpdate(
      view,
      {
        type: "guard_notice",
        prompt_id: "p1",
        message: "已等待 30s",
        terminal: false,
        transient: true,
      },
      2,
    );
    applyUpdate(
      view,
      {
        type: "guard_notice",
        prompt_id: "p1",
        message: "已等待 60s",
        terminal: false,
        transient: true,
      },
      3,
    );
    expect(view.blocks.filter((b) => b.kind === "status")).toMatchObject([
      { tone: "warn", text: "已等待 60s" },
    ]);
    // 收到模型输出即清除瞬态提醒
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "hi" } },
      4,
    );
    expect(view.blocks.some((b) => b.kind === "status")).toBe(false);

    // 本回合失败后，再发起同回合重试（无新 user 块），应清掉旧错误块与错误 footer
    applyUpdate(view, { type: "error", prompt_id: "p1", message: "HTTP 502", retryable: false }, 5);
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: { role: "Assistant", content: [] },
        finish_reason: { Other: "error" },
        usage: { input_tokens: 0, output_tokens: 0 },
      },
      6,
    );
    expect(view.blocks.filter((b) => b.kind === "status" && b.tone === "error")).toHaveLength(1);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p2", model: "m", at_ms: 7 }, 7);
    expect(view.blocks.filter((b) => b.kind === "status")).toHaveLength(0);
    expect(view.blocks.filter((b) => b.kind === "footer")).toHaveLength(0);
  });

  it("纯空白正文在历史回放与直播中均不生成文本块且保持 text_spans 对齐", () => {
    const restored = entriesToBlocks([
      {
        id: "a1",
        at_ms: 5000,
        message: {
          role: "Assistant",
          content: [
            { Text: "\n\n\n\n" },
            { ToolCall: { id: "c1", name: "read", arguments: "{}" } },
            { Text: "实际说明" },
          ],
        },
        response: {
          model: "m",
          text_spans: [
            { start_ms: 1000, end_ms: 1100 },
            { start_ms: 4000, end_ms: 4500 },
          ],
        },
      },
    ]);
    const restoredTexts = restored.filter((block) => block.kind === "text");
    expect(restoredTexts).toMatchObject([{ text: "实际说明", startMs: 4000, endMs: 4500 }]);

    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m", at_ms: 100 }, 100);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "\n\n" } },
      200,
    );
    applyUpdate(
      view,
      {
        type: "tool_started",
        prompt_id: "p1",
        tool_call_id: "c1",
        name: "read",
        arguments: "{}",
      },
      300,
    );
    expect(view.blocks.filter((block) => block.kind === "text")).toHaveLength(0);

    applyUpdate(view, { type: "generation_started", prompt_id: "p1" }, 400);
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "\n\n" } },
      500,
    );
    applyUpdate(
      view,
      { type: "assistant_delta", prompt_id: "p1", delta: { type: "text", delta: "完成" } },
      600,
    );
    applyUpdate(
      view,
      {
        type: "prompt_finished",
        prompt_id: "p1",
        message: { role: "Assistant", content: [{ Text: "\n\n完成" }] },
        finish_reason: "Stop",
        usage: { input_tokens: 1, output_tokens: 1 },
      },
      700,
    );
    expect(view.blocks.filter((block) => block.kind === "text")).toMatchObject([
      { text: "\n\n完成", startMs: 600, endMs: 600 },
    ]);
  });

  it("prompt_started 与 steering_applied 立即写入 entryId，attachEntryIds 跳过合成用户条目并补齐附件", () => {
    const view = createView(INFO);
    appendLocalUser(view, "/skill:demo @src/app.ts", []);
    applyUpdate(view, {
      type: "prompt_started",
      prompt_id: "p1",
      model: "m1",
      at_ms: 100,
      user_entry_id: "u1",
    });
    applyUpdate(view, {
      type: "steering_applied",
      id: 2,
      text: "补充要求",
      entry_id: "u2",
    });
    expect(view.blocks.filter((block) => block.kind === "user")).toMatchObject([
      { text: "/skill:demo @src/app.ts", entryId: "u1" },
      { text: "补充要求", entryId: "u2" },
    ]);

    // 即使后端存在合成 User 条目（agent/goal_round），也不应阻塞历史回填或已绑定消息的附件同步。
    appendLocalUser(view, "第三条", []);
    attachEntryIds(view.blocks, [
      {
        id: "u1",
        at_ms: 100,
        message: {
          role: "User",
          content: [
            { Text: "<system-reminder>rewritten</system-reminder>" },
            { Text: '<moc-attachment path="src/app.ts" kind="file">\n...\n</moc-attachment>' },
          ],
        },
      },
      {
        id: "u3",
        at_ms: 200,
        message: { role: "User", content: [{ Text: "第三条" }] },
      },
      {
        id: "goal_1",
        at_ms: 250,
        goal_round: { goal_id: "g1", revision: 1, round: 1 },
        message: { role: "User", content: [{ Text: "继续目标" }] },
      },
    ]);
    expect(view.blocks.filter((block) => block.kind === "user")).toMatchObject([
      {
        entryId: "u1",
        attachments: [{ path: "src/app.ts", kind: "file" }],
      },
      { entryId: "u2" },
      { entryId: "u3" },
    ]);
  });
});

describe("本地 Note", () => {
  const note = (id: string, atMs: number, open?: boolean): NoteBlock => ({
    kind: "note",
    id,
    tone: "info",
    text: id,
    atMs,
    open,
  });

  it("最终正文只随 prompt_finished 到达时不能拼回便签上方的进度正文", () => {
    const view = createView(INFO);
    appendLocalUser(view, "检查", []);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 0 });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      block_id: "progress",
      delta: { type: "text", delta: "先检查" },
    });
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p",
      block_id: "thinking",
      delta: { type: "reasoning", delta: "核实" },
    });
    view.blocks.push(note("n", 1));
    applyUpdate(view, {
      type: "prompt_finished",
      prompt_id: "p",
      message: {
        role: "Assistant",
        content: [{ Text: "先检查" }, { Reasoning: { Text: { text: "核实" } } }, { Text: "完成" }],
      },
      finish_reason: "Stop",
      usage: { input_tokens: 1, output_tokens: 1 },
    });
    expect(view.blocks.map((block) => (block.kind === "text" ? block.text : block.kind))).toEqual([
      "user",
      "先检查",
      "reasoning",
      "note",
      "完成",
      "footer",
    ]);
  });
  it("新用户消息收起此前未手动切换的 Note，快照重载按稳定身份放回原位且不依赖时钟", () => {
    const view = createView(INFO);
    view.blocks.push(note("n-kept", 1, true), note("n-old", 2));
    appendLocalUser(view, "下一条", []);
    expect(view.blocks.slice(0, 2)).toMatchObject([{ open: true }, { open: false }]);

    const user = (id: string, entryId: string): Block => ({
      kind: "user",
      id,
      entryId,
      text: entryId,
      images: [],
      atMs: 0,
    });
    const footer = (id: string): Block => ({ kind: "footer", id, atMs: 0 });
    // Note 时间故意与历史时间完全错开，定位只看稳定身份。
    const previous: Block[] = [
      user("l0", "e0"),
      footer("l1"),
      note("n-head", 9e12),
      user("l2", "e1"),
      { kind: "text", id: "l3", entryId: "e2", text: "回复" },
      footer("l4"),
      note("n-mid", 9e12),
      user("l5", "e3"),
      { kind: "reasoning", id: "l6", sourceId: "response:reasoning:0", text: "思考" },
      note("n-tail", 0),
    ];
    // 重建后的首页不含更早的 e0，尾部多了新工具调用。
    let blocks: Block[] = [
      user("p0", "e1"),
      { kind: "text", id: "p1", entryId: "e2", text: "回复" },
      footer("p2"),
      user("p3", "e3"),
      { kind: "reasoning", id: "p4", sourceId: "response:reasoning:0", text: "思考" },
      {
        kind: "tool",
        id: "p5",
        toolCallId: "c1",
        name: "read",
        arguments: "{}",
        status: "running",
        isError: false,
        images: [],
        children: [],
        awaitingPermission: false,
      },
    ];
    blocks = mergeLocalNotes(previous, blocks);
    expect(blocks.map((block) => (block.kind === "note" ? block.id : block.kind))).toEqual([
      "n-head",
      "user",
      "text",
      "footer",
      "n-mid",
      "user",
      "reasoning",
      "n-tail",
      "tool",
    ]);
    // 末条用户消息之前的未结算 Note 收起，之后的保持展开。
    expect((blocks[0] as NoteBlock).open).toBe(false);
    expect((blocks[4] as NoteBlock).open).toBe(false);
    expect((blocks[7] as NoteBlock).open).toBeUndefined();
  });

  it("快照与落库保持多段正文和工具预览的边界，临时提示消失不移动 Note", () => {
    const user: TranscriptEntry = {
      id: "u",
      at_ms: 100,
      message: { role: "User", content: [{ Text: "检查" }] },
    };
    const view = createView(INFO);
    view.blocks = entriesToBlocks([user]);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p", model: "m", at_ms: 100 });
    const delta = (block_id: string, text: string) =>
      applyUpdate(view, {
        type: "assistant_delta",
        prompt_id: "p",
        block_id,
        delta: { type: "text", delta: text },
      });
    delta("r:text:0", "第一段");
    view.blocks.push({ kind: "status", id: "temporary", tone: "warn", text: "临时提示" });
    view.blocks.push(note("n-text", 9e12, true));
    delta("r:text:1", "第二段");
    applyUpdate(view, {
      type: "tool_preview",
      prompt_id: "p",
      preview_id: "preview-1",
      name: "read",
      preview: { target: "file", summary: "", body: "", truncated: false },
    });
    view.blocks.push(note("n-tool", 0, false));
    const restored = createView(INFO);
    restored.blocks = entriesToBlocks([user]);
    hydrateLiveOperation(restored, {
      operation_id: "op",
      kind: "prompt",
      phase: "running",
      prompt_id: "p",
      started_at_ms: 100,
      pending_blocks: [
        { id: "r:text:0", sequence: 2, delta: { type: "text", delta: "第一段" } },
        { id: "r:text:1", sequence: 4, delta: { type: "text", delta: "第二段" } },
        { id: "r:text:3", sequence: 8, delta: { type: "text", delta: "新增正文" } },
      ],
      active_tools: [
        {
          tool_call_id: "real-1",
          preview_id: "preview-1",
          sequence: 6,
          name: "read",
          arguments: "",
          status: "previewing",
        },
      ],
    });
    restored.blocks = mergeLocalNotes(view.blocks, restored.blocks);
    const order = (blocks: Block[]) => blocks.map((b) => (b.kind === "note" ? b.id : b.kind));
    expect(order(restored.blocks)).toEqual([
      "user",
      "text",
      "n-text",
      "text",
      "tool",
      "n-tool",
      "text",
    ]);
    const entry: TranscriptEntry = {
      id: "a",
      at_ms: 200,
      finish_reason: "ToolCalls",
      response: { model: "m", block_ids: ["r:text:0", "r:text:1", "preview-1", "r:text:3"] },
      message: {
        role: "Assistant",
        content: [
          { Text: "第一段" },
          { Text: "第二段" },
          { ToolCall: { id: "real-1", name: "read", arguments: "{}" } },
          { Text: "新增正文" },
        ],
      },
    };
    const committed = mergeLocalNotes(restored.blocks, entriesToBlocks([user, entry]));
    expect(order(committed)).toEqual(order(restored.blocks));
    expect(committed.filter((b) => b.kind === "note")).toMatchObject([
      { id: "n-text", open: true },
      { id: "n-tool", open: false },
    ]);
    const fromHistory = createView(INFO);
    fromHistory.blocks = committed;
    hydrateLiveOperation(fromHistory, {
      operation_id: "op",
      kind: "prompt",
      phase: "running",
      prompt_id: "p",
      started_at_ms: 100,
      active_tools: [
        { tool_call_id: "real-1", name: "read", arguments: "{}", status: "running", sequence: 6 },
      ],
    });
    expect(order(fromHistory.blocks)).toEqual(order(committed));
  });
});

// 压缩保存触发 history_reset，完成事件可能早于或晚于重建快照。
it("压缩完成记录从历史恢复，迟到终态与进行中占位合并且不重复", () => {
  const entry = {
    id: "compact-1",
    at_ms: 8_000,
    message: { role: "Custom", content: [] },
    compaction: {
      method: "soft",
      tokens_before: 120_000,
      tokens_after: 24_000,
      duration_ms: 6_000,
      full: true,
      stages: [
        { method: "shake", tokens_before: 120_000, tokens_after: 100_000 },
        { method: "soft", tokens_before: 100_000, tokens_after: 24_000 },
      ],
    },
  } satisfies TranscriptEntry;
  const done: SessionUpdate = {
    type: "context_compacted",
    entry_id: entry.id,
    method: "soft",
    tokens_before: 120_000,
    tokens_after: 24_000,
    duration_ms: 6_000,
    full: true,
    stages: entry.compaction.stages,
  };
  const view = createView(INFO);
  applyUpdate(view, { type: "context_compaction_started" }, 2_000);
  applyUpdate(view, done, 8_000);
  expect(view.blocks).toMatchObject([
    { kind: "status", entryId: entry.id, compaction: { phase: "done", durationMs: 6_000 } },
  ]);
  // 快照边界已包含完成事件时，不依赖再次收到该事件。
  view.blocks = entriesToBlocks([entry]);
  hydrateLiveOperation(view, null);
  expect(view.blocks).toMatchObject([
    {
      kind: "status",
      entryId: entry.id,
      compaction: {
        phase: "done",
        tokensBefore: 120_000,
        tokensAfter: 24_000,
        durationMs: 6_000,
        full: true,
        stages: entry.compaction.stages,
      },
    },
  ]);
  expect(groupTurns(view.blocks)[0].segments[0].kind).toBe("compaction");
  // 快照取在 checkpoint 写入与完成通知之间，恢复出的占位不能留下第二条记录。
  applyUpdate(view, { type: "context_compaction_started" }, 8_001);
  applyUpdate(view, done, 8_002);
  applyUpdate(view, done, 8_003);
  expect(view.blocks).toHaveLength(1);
  expect(view.compactingId).toBeNull();
  expect(
    entriesToBlocks([{ ...entry, compaction: { ...entry.compaction, duration_ms: undefined } }])[0],
  ).toMatchObject({
    compaction: { phase: "done", durationMs: undefined },
  });
});

it("手动压缩快照与开始事件共用占位，操作取消或重同步时不残留进行中提示", () => {
  const view = createView(INFO);
  hydrateLiveOperation(view, {
    operation_id: "op",
    kind: "compact",
    phase: "compacting",
    compacting: true,
    started_at_ms: 1,
  });
  const id = view.compactingId;
  applyUpdate(view, { type: "context_compaction_started" });
  expect(view.blocks).toMatchObject([{ id, compaction: { phase: "running" } }]);
  applyUpdate(view, {
    type: "operation_finished",
    outcome: { operation_id: "op", kind: "compact", phase: "cancelled", finished_at_ms: 2 },
  });
  expect(view.compactingId).toBeNull();
  expect(view.blocks).toEqual([]);
  applyUpdate(view, { type: "context_compaction_started" });
  hydrateLiveOperation(view, null);
  expect(view.blocks).toEqual([]);
});

it("会话私有工件改动不进入 view.diffs 与 historyDiffs，真实工作区改动照常统计", () => {
  const widgetDiff: ToolDiff = {
    files: [
      {
        path: "artifact://widgets/context-popover-mockup.html",
        hunks: [
          {
            old_start: 0,
            new_start: 1,
            lines: [{ kind: "insert", old_no: null, new_no: 1, text: "<title>Mockup</title>" }],
          },
        ],
      },
    ],
    truncated: false,
  };
  const view = createView(INFO);
  applyUpdate(view, {
    type: "tool_started",
    prompt_id: "p1",
    tool_call_id: "w1",
    name: "write",
    arguments: '{"path":"artifact://widgets/context-popover-mockup.html"}',
  });
  applyUpdate(view, {
    type: "tool_finished",
    prompt_id: "p1",
    tool_call_id: "w1",
    name: "write",
    arguments: '{"path":"artifact://widgets/context-popover-mockup.html"}',
    status: "completed",
    result: { tool_call_id: "w1", content: "ok", is_error: false },
    duration_ms: 5,
    diff: widgetDiff,
  });
  // 工具块本身保留原始 diff，但全局 view.diffs 与历史汇总均剔除会话私有工件。
  expect((view.blocks[0] as ToolBlock).diff).toEqual(widgetDiff);
  expect(view.diffs).toHaveLength(0);
  expect(historyDiffs(view.blocks)).toHaveLength(0);
});

it("provider_waiting 实时更新/清理门禁状态，且快照恢复保留原始 at_ms 倒计时基准", () => {
  const view = createView(INFO);
  applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 1000 });
  applyUpdate(view, {
    type: "provider_waiting",
    prompt_id: "p1",
    wait: {
      provider: "cpa-cx",
      kind: "cooldown",
      wait_ms: 12000,
      message: "12.0s 后发送请求 · 供应商 cpa-cx 限流冷却中",
      at_ms: 1500,
    },
  });
  expect(view.live?.providerWait?.kind).toBe("cooldown");
  expect(view.blocks.filter((b) => b.kind === "status")).toMatchObject([
    {
      tone: "warn",
      providerWait: { kind: "cooldown", startedAt: 1500, deadline: 13500 },
    },
  ]);

  applyUpdate(view, { type: "provider_waiting", prompt_id: "p1", wait: null });
  expect(view.live?.providerWait).toBeUndefined();
  expect(view.blocks.filter((b) => b.kind === "status")).toHaveLength(0);

  // 快照水合时 retry_notice 与 provider_wait 均应以服务端 at_ms 计算截止时间，切标签不重置倒计时。
  const hydrated = createView(INFO);
  hydrateLiveOperation(hydrated, {
    operation_id: "op1",
    kind: "prompt",
    phase: "running",
    started_at_ms: 1000,
    prompt_id: "p2",
    model: "m1",
    retry_notice: {
      message: "30.0s 后重试（2/10）· HTTP 429",
      retry_in_ms: 30000,
      attempt: 2,
      max_attempts: 10,
      reason: "HTTP 429",
      at_ms: 2000,
    },
    provider_wait: {
      provider: "cpa-cx",
      kind: "concurrency",
      in_flight: 1,
      limit: 1,
      message: "并发已满",
      at_ms: 2500,
    },
  });
  expect(hydrated.live?.retryWait).toEqual({ attempt: 2, maxAttempts: 10 });
  expect(hydrated.live?.providerWait?.kind).toBe("concurrency");
  expect(hydrated.blocks.filter((b) => b.kind === "status")).toMatchObject([
    { retryWait: { startedAt: 2000, deadline: 32000, attempt: 2, maxAttempts: 10 } },
    { providerWait: { kind: "concurrency", startedAt: 2500, inFlight: 1, limit: 1 } },
  ]);
});

it("终态错误详情经回放/快照/operation_finished 多路径恢复且不重复，冷重启回退结构化诊断", () => {
  // 1. 历史回放带运行时 error 与持久化 failure：同时还原 status(error) 与 footer.failure
  const blocks = entriesToBlocks([
    { id: "u1", at_ms: 1, message: { role: "User", content: [{ Text: "帮我检查" }] } },
    {
      id: "end1",
      at_ms: 2,
      message: { role: "Custom", content: [] },
      finish_reason: { Other: "error" },
      failure: {
        category: "api",
        phase: "request",
        retryable: false,
        attempts: 1,
        http_status: 429,
      },
      error: "Upstream usage limit reached",
    },
  ]);
  expect(blocks.filter((b) => b.kind === "status")).toMatchObject([
    { tone: "error", text: "Upstream usage limit reached" },
  ]);
  expect(blocks.find((b) => b.kind === "footer")).toMatchObject({
    finishReason: { Other: "error" },
    failure: { category: "api", http_status: 429, retryable: false, attempts: 1 },
  });

  // 2. hydrateLastOutcome：末轮无错误块时补回，已有错误块时不重复，正常 Stop 轮不误挂
  const withFooterOnly = createView(INFO);
  withFooterOnly.blocks = [
    { kind: "user", id: "u1", text: "你好", images: [], atMs: 1 },
    { kind: "footer", id: "f1", finishReason: { Other: "error" }, atMs: 2 },
  ];
  const failedOutcome = {
    operation_id: "op1",
    kind: "prompt" as const,
    phase: "failed" as const,
    finished_at_ms: 10,
    error: "HTTP 502 Bad Gateway",
  };
  hydrateLastOutcome(withFooterOnly, failedOutcome);
  expect(withFooterOnly.blocks.filter((b) => b.kind === "status")).toMatchObject([
    { tone: "error", text: "HTTP 502 Bad Gateway" },
  ]);
  hydrateLastOutcome(withFooterOnly, failedOutcome);
  expect(withFooterOnly.blocks.filter((b) => b.kind === "status")).toHaveLength(1);

  const completedView = createView(INFO);
  completedView.blocks = [
    { kind: "user", id: "u2", text: "完成", images: [], atMs: 1 },
    { kind: "text", id: "t2", text: "好的" },
    { kind: "footer", id: "f2", finishReason: "Stop", atMs: 2 },
  ];
  hydrateLastOutcome(completedView, failedOutcome);
  expect(completedView.blocks.filter((b) => b.kind === "status")).toHaveLength(0);

  // 3. operation_finished 补录：若中间路径未发 SessionUpdate::Error，结束时仍补错误块
  const live = createView(INFO);
  live.blocks = [{ kind: "user", id: "u3", text: "执行", images: [], atMs: 1 }];
  applyUpdate(live, { type: "prompt_started", prompt_id: "p3", model: "m1", at_ms: 2 });
  applyUpdate(live, {
    type: "prompt_finished",
    prompt_id: "p3",
    message: { role: "Assistant", content: [] },
    finish_reason: { Other: "error" },
    usage: { input_tokens: 0, output_tokens: 0 },
  });
  applyUpdate(live, {
    type: "operation_finished",
    outcome: {
      operation_id: "op3",
      kind: "prompt",
      phase: "failed",
      finished_at_ms: 5,
      error: "compaction failed: timeout",
    },
  });
  expect(live.blocks.filter((b) => b.kind === "status")).toMatchObject([
    { tone: "error", text: "compaction failed: timeout" },
  ]);

  // 4. 冷重启仅有持久化 PromptFailure 时，incompleteNoticeInfo 输出结构化诊断而非裸错误
  const diag = incompleteNoticeInfo(
    { Other: "error" },
    {
      category: "api",
      phase: "request",
      retryable: false,
      attempts: 3,
      http_status: 429,
    },
  );
  expect(diag.tone).toBe("error");
  expect(diag.text).toContain("HTTP 429");
  expect(diag.text).toContain("3");
});

it("恢复摘要不重复计算蜂群成员，恢复调度后保留无关工作", () => {
  const view = createView(INFO);
  view.swarm = {
    root_id: INFO.id,
    swarm_id: "sw_1",
    head: 0,
    revision: 1,
    version: 1,
    phase: "running",
    title: "验收",
    automatic: false,
    paused: true,
    pulse: { members: 3, working: 0, queued: 0, interrupted: 2 },
  };
  setRecoverableWork(view, { suspended_agents: 3, active_goal: true });
  expect(view.recoverable).toMatchObject({ suspended_agents: 1, active_goal: true });
  expect(recoverableSwarm(view)?.pulse?.interrupted).toBe(2);
  const idle = { ...view.swarm, revision: 2, pulse: undefined };
  applyUpdate(view, { type: "swarm_changed", summary: idle });
  expect(recoverableSwarm(view)?.paused).toBe(true);
  applyUpdate(view, { type: "swarm_changed", summary: { ...idle, revision: 3, paused: false } });
  expect(recoverableSwarm(view)).toBeNull();
  expect(view.recoverable).toMatchObject({ suspended_agents: 1, active_goal: true });
  expect(recoverableSwarm({ ...view, swarm: { ...idle, root_id: "other" } })).toBeNull();
  expect(recoverableSwarm({ ...view, swarm: { ...idle, phase: "off" } })).toBeNull();
});

it("swarm_wake 历史回放与实时事件渲染为活动块且按 entry_id 去重，不冒充用户消息", () => {
  const restored = entriesToBlocks([
    {
      id: "e_wake_1",
      at_ms: 1000,
      message: {
        role: "Custom",
        content: [
          {
            Text: "Board update through #103. Read relevant posts with read_board before responding.",
          },
        ],
      },
      swarm_wake: { swarm_id: "sw_1", kind: "board", head: 103 },
    },
  ]);
  expect(restored).toMatchObject([
    {
      kind: "swarm-wake",
      entryId: "e_wake_1",
      swarmId: "sw_1",
      wakeKind: "board",
      head: 103,
      atMs: 1000,
    },
  ]);
  expect(
    startsHistoryTurn({
      id: "e_wake_1",
      at_ms: 1000,
      message: { role: "Custom", content: [{ Text: "Board update through #103." }] },
      swarm_wake: { swarm_id: "sw_1", kind: "board", head: 103 },
    }),
  ).toBe(false);

  const view = createView(INFO);
  applyUpdate(view, {
    type: "swarm_wake",
    entry_id: "e_wake_2",
    at_ms: 2000,
    meta: { swarm_id: "sw_1", kind: "board", head: 109 },
    body: "Board update through #109. Read relevant posts with read_board before responding.",
  });
  // 重复回放同一 entry_id 应去重
  applyUpdate(view, {
    type: "swarm_wake",
    entry_id: "e_wake_2",
    at_ms: 2000,
    meta: { swarm_id: "sw_1", kind: "board", head: 109 },
    body: "Board update through #109. Read relevant posts with read_board before responding.",
  });
  expect(view.blocks.filter((b) => b.kind === "user")).toHaveLength(0);
  expect(view.blocks.filter((b) => b.kind === "swarm-wake")).toMatchObject([
    { entryId: "e_wake_2", swarmId: "sw_1", wakeKind: "board", head: 109, atMs: 2000 },
  ]);
});

describe("瞬态通知标记与活动工具路径索引", () => {
  it("瞬态/门禁/重试通知标记随插入、跨 prompt 清理与快照水合精确同步", () => {
    const view = createView(INFO);
    expect(view.hasRetryNotice).toBe(false);
    expect(view.hasProviderWaitNotice).toBe(false);
    expect(view.hasTransientNotice).toBe(false);

    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 100 });
    applyUpdate(view, {
      type: "guard_notice",
      prompt_id: "p1",
      message: "慢请求等待中",
      transient: true,
      terminal: false,
    });
    applyUpdate(view, {
      type: "guard_notice",
      prompt_id: "p2",
      message: "另一提示等待中",
      transient: true,
      terminal: false,
    });
    applyUpdate(view, {
      type: "provider_waiting",
      prompt_id: "p1",
      wait: {
        provider: "openai",
        kind: "cooldown",
        wait_ms: 5000,
        message: "限流冷却中",
        at_ms: 200,
      },
    });
    applyUpdate(view, {
      type: "generation_retry",
      prompt_id: "p1",
      message: "即将重试",
      retry_in_ms: 1000,
    });
    expect(view.hasRetryNotice).toBe(true);
    // generation_retry 会先清理同 prompt 的 providerWait 与 transient，保留 p2 的 transient。
    expect(view.hasProviderWaitNotice).toBe(false);
    expect(view.hasTransientNotice).toBe(true);

    // 重新为 p1 挂上 transient 与 providerWait，再验证 assistant_delta 精确清理 p1 且保留 p2。
    applyUpdate(view, {
      type: "guard_notice",
      prompt_id: "p1",
      message: "慢请求等待中",
      transient: true,
      terminal: false,
    });
    applyUpdate(view, {
      type: "provider_waiting",
      prompt_id: "p1",
      wait: {
        provider: "openai",
        kind: "cooldown",
        wait_ms: 5000,
        message: "限流冷却中",
        at_ms: 250,
      },
    });
    expect(view.hasProviderWaitNotice).toBe(true);
    expect(view.hasTransientNotice).toBe(true);

    // p1 恢复文本输出：只清理 p1 的 transient 与 providerWait；p2 的 transient 仍在，标记保持 true。
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p1",
      delta: { type: "text", delta: "继续输出" },
    });
    expect(view.hasProviderWaitNotice).toBe(false);
    expect(view.hasTransientNotice).toBe(true);
    expect(view.blocks.filter((b) => b.kind === "status" && b.transient)).toHaveLength(1);

    // 清理 p2 的 transient 后，标记归 false。
    applyUpdate(view, {
      type: "assistant_delta",
      prompt_id: "p2",
      delta: { type: "reasoning", delta: "思考" },
    });
    expect(view.hasTransientNotice).toBe(false);
    expect(view.blocks.filter((b) => b.kind === "status" && b.transient)).toHaveLength(0);

    // generation_started 清理 retryWait 后，hasRetryNotice 归 false。
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" });
    expect(view.hasRetryNotice).toBe(false);
    expect(view.blocks.filter((b) => b.kind === "status" && b.retryWait)).toHaveLength(0);

    // 快照水合应同步恢复三类通知标记，并在后续流式增量到来时正确清理。
    const hydrated = createView(INFO);
    hydrateLiveOperation(hydrated, {
      operation_id: "op-hydrate",
      kind: "prompt",
      phase: "running",
      prompt_id: "p3",
      started_at_ms: 1000,
      retry_notice: { message: "重试中", retry_in_ms: 2000, at_ms: 1100 },
      provider_wait: {
        provider: "anthropic",
        kind: "concurrency",
        message: "并发排队",
        at_ms: 1200,
      },
      guard_notice: { message: "等待首字", transient: true, terminal: false },
    });
    expect(hydrated.hasRetryNotice).toBe(true);
    expect(hydrated.hasProviderWaitNotice).toBe(true);
    expect(hydrated.hasTransientNotice).toBe(true);

    applyUpdate(hydrated, {
      type: "assistant_delta",
      prompt_id: "p3",
      delta: { type: "text", delta: "你好" },
    });
    expect(hydrated.hasProviderWaitNotice).toBe(false);
    expect(hydrated.hasTransientNotice).toBe(false);
    expect(hydrated.hasRetryNotice).toBe(true);
  });

  it("活动工具路径索引支持预览转正、嵌套子工具、计划插槽位移与结束清理", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 100 });

    // 1. tool_preview -> tool_previews_resolved -> tool_started 更新索引键
    applyUpdate(view, {
      type: "tool_preview",
      prompt_id: "p1",
      preview_id: "prev-exec",
      name: "execute",
      preview: {
        target: "",
        summary: "执行脚本",
        body: "",
        language: null,
        truncated: false,
        calls: [
          { name: "read", target: "a.ts", complete: true },
          { name: "grep", target: "needle", complete: true },
        ],
      },
    });
    expect(view.activeToolPaths["prev-exec"]).toEqual([0]);

    applyUpdate(view, {
      type: "tool_previews_resolved",
      prompt_id: "p1",
      calls: [{ preview_id: "prev-exec", tool_call_id: "exec-1" }],
    });
    expect(view.activeToolPaths["prev-exec"]).toBeUndefined();
    expect(view.activeToolPaths["exec-1"]).toEqual([0]);

    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p1",
      tool_call_id: "exec-1",
      name: "execute",
      arguments: "{}",
    });

    // 2. 先认领第二个计划子调用，再插入未命中的子调用触发 splice 位移
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p1",
      parent_tool_call_id: "exec-1",
      tool_call_id: "child-grep",
      name: "grep",
      arguments: '{"pattern":"needle"}',
    });
    expect(view.activeToolPaths["child-grep"]).toEqual([0, 1]);

    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p1",
      parent_tool_call_id: "exec-1",
      tool_call_id: "child-bash",
      name: "bash",
      arguments: '{"command":"ls"}',
    });
    // child-bash 插在剩余 planned(read) 之前（下标 0），child-grep 同步重索引到下标 2。
    expect(view.activeToolPaths["child-bash"]).toEqual([0, 0]);
    expect(view.activeToolPaths["child-grep"]).toEqual([0, 2]);

    applyUpdate(view, {
      type: "tool_progress",
      prompt_id: "p1",
      tool_call_id: "child-grep",
      rows: [{ agent_id: "a1", title: "3 matches", status: "running", elapsed_ms: 100 }],
    });
    applyUpdate(view, {
      type: "tool_progress",
      prompt_id: "p1",
      tool_call_id: "child-bash",
      rows: [{ agent_id: "a2", title: "README.md", status: "running", elapsed_ms: 200 }],
    });

    const parent = view.blocks[0] as ToolBlock;
    expect(parent.children[0].toolCallId).toBe("child-bash");
    expect(parent.children[0].progress).toEqual([
      { agent_id: "a2", title: "README.md", status: "running", elapsed_ms: 200 },
    ]);
    expect(parent.children[2].toolCallId).toBe("child-grep");
    expect(parent.children[2].progress).toEqual([
      { agent_id: "a1", title: "3 matches", status: "running", elapsed_ms: 100 },
    ]);

    // 3. 工具结束后从 activeToolPaths 清理
    applyUpdate(view, {
      type: "tool_finished",
      prompt_id: "p1",
      parent_tool_call_id: "exec-1",
      tool_call_id: "child-bash",
      name: "bash",
      arguments: '{"command":"ls"}',
      status: "completed",
      result: { tool_call_id: "child-bash", content: "ok", is_error: false },
    });
    expect(view.activeToolPaths["child-bash"]).toBeUndefined();
    expect(view.activeToolPaths["child-grep"]).toEqual([0, 2]);

    // 4. resolveToolPreviews() 裁剪未认领的计划子调用时同步重索引剩余活动子工具
    applyUpdate(view, { type: "generation_started", prompt_id: "p1" });
    expect(view.activeToolPaths["child-grep"]).toEqual([0, 1]);
    expect((view.blocks[0] as ToolBlock).children[1].toolCallId).toBe("child-grep");

    // 5. 移除前置通知块时平移后续活动工具的根下标
    const shiftedView = createView(INFO);
    applyUpdate(shiftedView, { type: "prompt_started", prompt_id: "p2", model: "m1", at_ms: 100 });
    applyUpdate(shiftedView, {
      type: "provider_waiting",
      prompt_id: "p2",
      wait: {
        provider: "openai",
        kind: "cooldown",
        wait_ms: 3000,
        message: "限流冷却中",
        at_ms: 110,
      },
    });
    applyUpdate(shiftedView, {
      type: "tool_started",
      prompt_id: "p2",
      tool_call_id: "after-wait",
      name: "bash",
      arguments: '{"command":"pwd"}',
    });
    expect(shiftedView.activeToolPaths["after-wait"]).toEqual([1]);
    applyUpdate(shiftedView, { type: "provider_waiting", prompt_id: "p2", wait: null });
    expect(shiftedView.hasProviderWaitNotice).toBe(false);
    expect(shiftedView.activeToolPaths["after-wait"]).toEqual([0]);
  });

  it("prompt_rewound 与外部块前插导致下标错位时安全失效并回退定位，不丢失 tool_progress", () => {
    const view = createView(INFO);
    applyUpdate(view, { type: "prompt_started", prompt_id: "p1", model: "m1", at_ms: 100 });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p1",
      tool_call_id: "call-1",
      name: "execute",
      arguments: "{}",
    });
    applyUpdate(view, {
      type: "tool_started",
      prompt_id: "p1",
      parent_tool_call_id: "call-1",
      tool_call_id: "child-1",
      name: "bash",
      arguments: '{"command":"echo hi"}',
    });
    expect(view.activeToolPaths["child-1"]).toEqual([0, 0]);

    // 模拟外部前插旧历史页但未显式刷新索引：旧路径 [0, 0] 指向已偏移的 user 块。
    view.blocks.unshift({
      kind: "user",
      id: "older-u1",
      text: "更早的提问",
      images: [],
      atMs: 1,
    });
    applyUpdate(view, {
      type: "tool_progress",
      prompt_id: "p1",
      tool_call_id: "child-1",
      rows: [{ agent_id: "a1", title: "回退命中", status: "running", elapsed_ms: 50 }],
    });
    // 命中回退并自动修复路径为 [1, 0]。
    expect(view.activeToolPaths["child-1"]).toEqual([1, 0]);
    expect((view.blocks[1] as ToolBlock).children[0].progress).toEqual([
      { agent_id: "a1", title: "回退命中", status: "running", elapsed_ms: 50 },
    ]);

    // prompt_rewound 撤销当前 generation 的工具并清空路径缓存。
    applyUpdate(view, { type: "prompt_rewound", replayed_tools: false });
    expect(view.activeToolPaths).toEqual({});
    expect(view.blocks.some((b) => b.kind === "tool")).toBe(false);
  });

  it("hydrateLiveOperation 在恢复运行态清理历史终态错误，但不影响压缩操作与当前活告警", () => {
    const historyEntries = [
      { id: "u1", at_ms: 1, message: { role: "User" as const, content: [{ Text: "批量处理" }] } },
      {
        id: "end1",
        at_ms: 2,
        message: { role: "Custom" as const, content: [] },
        finish_reason: { Other: "error" },
        error: "HTTP 400 当前会话模型已回复 105 轮，达到上限",
      },
      {
        id: "cmp1",
        at_ms: 3,
        message: { role: "Custom" as const, content: [] },
        compaction: { method: "soft", tokens_before: 120_000, tokens_after: 25_000 },
      },
    ];

    // 仅压缩操作进行中时保留先前错误，便于压缩完成后继续重试。
    const compacting = createView(INFO);
    compacting.blocks = entriesToBlocks(historyEntries);
    hydrateLiveOperation(compacting, {
      operation_id: "op-compact",
      kind: "compact",
      phase: "compacting",
      started_at_ms: 4,
      compacting: true,
    });
    expect(compacting.blocks.some((b) => b.kind === "status" && b.tone === "error")).toBe(true);

    // 已启动的 prompt / retry 水合时清掉历史终态错误与错误尾注，同时保留当前操作自己的 guard_notice。
    const resumed = createView(INFO);
    resumed.blocks = entriesToBlocks(historyEntries);
    hydrateLiveOperation(resumed, {
      operation_id: "op-retry",
      kind: "retry",
      phase: "running",
      prompt_id: "p2",
      started_at_ms: 5,
      guard_notice: { message: "等待首字", transient: true, terminal: false },
    });
    expect(resumed.blocks.some((b) => b.kind === "status" && b.tone === "error")).toBe(false);
    expect(resumed.blocks.some((b) => b.kind === "footer")).toBe(false);
    expect(resumed.blocks.filter((b) => b.kind === "status" && b.transient)).toHaveLength(1);

    // 中途非致命错误之后若继续执行了工具，最后又通过 operation_finished 失败时仍应补齐新的终态错误。
    const afterMidErr = createView(INFO);
    afterMidErr.blocks = [
      { kind: "user", id: "u2", text: "继续", images: [], atMs: 1 },
      { kind: "status", id: "mid-err", tone: "error", text: "上下文压缩失败: timeout" },
      {
        kind: "tool",
        id: "t1",
        toolCallId: "c1",
        name: "read",
        arguments: '{"path":"a.ts"}',
        status: "completed",
        isError: false,
        images: [],
        children: [],
        awaitingPermission: false,
      },
      { kind: "footer", id: "f2", finishReason: { Other: "error" }, atMs: 10 },
    ];
    applyUpdate(afterMidErr, {
      type: "operation_finished",
      outcome: {
        operation_id: "op-fail",
        kind: "prompt",
        phase: "failed",
        prompt_id: "p3",
        finished_at_ms: 10,
        error: "HTTP 502 Bad Gateway",
      },
    });
    expect(
      afterMidErr.blocks
        .filter((b): b is Extract<Block, { kind: "status" }> => b.kind === "status")
        .map((b) => b.text),
    ).toEqual(["上下文压缩失败: timeout", "HTTP 502 Bad Gateway"]);
  });

  it("疑似降智提醒支持历史水合、同波原地升级与静音移除", () => {
    const active = {
      id: "d1",
      at_ms: 10,
      message: { role: "Custom" as const, content: [] },
      degradation: {
        wave_id: "wave_1",
        model: "p/m",
        signals: ["upstream_tokens"],
        summary: "token 2.15×",
        evidence: ["ev1"],
        dismissed: false,
      },
    };
    const dismissed = {
      id: "d2",
      at_ms: 20,
      message: { role: "Custom" as const, content: [] },
      degradation: {
        wave_id: "wave_old",
        model: "p/m",
        signals: ["upstream_tokens"],
        summary: "token 2.00×",
        evidence: ["old"],
        dismissed: true,
      },
    };
    const view = createView(INFO);
    view.blocks = entriesToBlocks([dismissed, active]);
    const degBlocks = () =>
      view.blocks.filter(
        (b): b is Extract<Block, { kind: "status" }> =>
          b.kind === "status" && Boolean(b.degradation),
      );
    expect(degBlocks()).toHaveLength(1);
    expect(degBlocks()[0]?.degradation?.wave_id).toBe("wave_1");

    // 同波升级原地替换，不堆叠第二条。
    applyUpdate(view, {
      type: "degradation_notice",
      entry_id: "d3",
      at_ms: 30,
      notice: {
        wave_id: "wave_1",
        model: "p/m",
        signals: ["upstream_tokens", "behavior_loop"],
        summary: "token 2.15× · loop",
        evidence: ["ev1", "ev2"],
        dismissed: false,
      },
    });
    expect(degBlocks()).toHaveLength(1);
    expect(degBlocks()[0]?.degradation?.evidence).toEqual(["ev1", "ev2"]);

    // 静音事件移除该波提醒。
    applyUpdate(view, { type: "degradation_dismissed", wave_id: "wave_1" });
    expect(degBlocks()).toHaveLength(0);
  });
});
