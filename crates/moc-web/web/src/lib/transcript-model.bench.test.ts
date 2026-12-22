import { castDraft, enablePatches, produceWithPatches } from "immer";
import { describe, expect, it } from "vitest";
import type { SessionInfo, SessionUpdate } from "@/protocol/types";
import { applyUpdate, createView, type SessionView, type ToolBlock } from "./transcript-model";

enablePatches();

const INFO: SessionInfo = {
  id: "bench-session",
  title: "基准测试会话",
  cwd: "/tmp",
  model: "test/model",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  grill: "off",
  fast_mode: false,
  created_at_ms: 0,
  updated_at_ms: 0,
};

/** 构造包含 1,000 个历史块（含嵌套历史子工具）的会话视图，用于压测流式增量与工具进度热路径。 */
function buildLargeSession(blockCount = 1_000): SessionView {
  const view = createView(INFO);
  for (let i = 0; i < blockCount; i++) {
    if (i % 5 === 0) {
      view.blocks.push({
        kind: "user",
        id: `h-u-${i}`,
        text: `历史提问 ${i}`,
        images: [],
        atMs: i * 10,
      });
    } else if (i % 5 === 1) {
      view.blocks.push({
        kind: "reasoning",
        id: `h-r-${i}`,
        text: `历史思考 ${i}`,
        atMs: i * 10 + 1,
        durationMs: 100,
      });
    } else if (i % 5 === 2) {
      const childA: ToolBlock = {
        kind: "tool",
        id: `h-t-${i}-c0`,
        toolCallId: `hist-call-${i}-c0`,
        name: "read",
        arguments: '{"path":"a.ts"}',
        status: "completed",
        isError: false,
        images: [],
        children: [],
        awaitingPermission: false,
        atMs: i * 10 + 2,
      };
      const childB: ToolBlock = {
        kind: "tool",
        id: `h-t-${i}-c1`,
        toolCallId: `hist-call-${i}-c1`,
        name: "grep",
        arguments: '{"pattern":"foo"}',
        status: "completed",
        isError: false,
        images: [],
        children: [],
        awaitingPermission: false,
        atMs: i * 10 + 2,
      };
      view.blocks.push({
        kind: "tool",
        id: `h-t-${i}`,
        toolCallId: `hist-call-${i}`,
        name: "execute",
        arguments: "{}",
        status: "completed",
        isError: false,
        images: [],
        children: [childA, childB],
        awaitingPermission: false,
        atMs: i * 10 + 2,
      });
    } else if (i % 5 === 3) {
      view.blocks.push({
        kind: "text",
        id: `h-x-${i}`,
        text: `历史回复正文 ${i}`,
        startMs: i * 10 + 3,
        endMs: i * 10 + 4,
      });
    } else {
      view.blocks.push({
        kind: "footer",
        id: `h-f-${i}`,
        model: INFO.model,
        durationMs: 200,
        finishReason: "Stop",
        atMs: i * 10 + 5,
      });
    }
  }
  return view;
}

describe("transcript-model 热路径基准（1,000 块会话 + 500 次 produceWithPatches）", () => {
  it("基准：500 次流式 assistant_delta（reasoning + text）", () => {
    let state = { bySession: { [INFO.id]: buildLargeSession(1_000) } };
    [state] = produceWithPatches(state, (draft) => {
      applyUpdate(
        draft.bySession[INFO.id],
        { type: "prompt_started", prompt_id: "p1", model: INFO.model, at_ms: 10_000 },
        10_000,
      );
    });

    const start = performance.now();
    for (let i = 0; i < 500; i++) {
      const update: SessionUpdate =
        i < 250
          ? {
              type: "assistant_delta",
              prompt_id: "p1",
              block_id: "r1",
              delta: { type: "reasoning", delta: `思考${i} ` },
            }
          : {
              type: "assistant_delta",
              prompt_id: "p1",
              block_id: "t1",
              delta: { type: "text", delta: `正文${i} ` },
            };
      [state] = produceWithPatches(state, (draft) => {
        applyUpdate(draft.bySession[INFO.id], update, 10_000 + i);
      });
    }
    const elapsedMs = performance.now() - start;
    console.info(`[bench] 500x assistant_delta on 1,000-block session: ${elapsedMs.toFixed(2)} ms`);

    const blocks = state.bySession[INFO.id].blocks;
    expect(blocks.at(-2)?.kind).toBe("reasoning");
    expect(blocks.at(-1)?.kind).toBe("text");
  });

  it("基准：500 次嵌套子工具 tool_progress", () => {
    let state = { bySession: { [INFO.id]: buildLargeSession(1_000) } };
    [state] = produceWithPatches(state, (draft) => {
      const view = draft.bySession[INFO.id];
      applyUpdate(
        view,
        { type: "prompt_started", prompt_id: "p1", model: INFO.model, at_ms: 10_000 },
        10_000,
      );
      applyUpdate(
        view,
        {
          type: "tool_started",
          prompt_id: "p1",
          tool_call_id: "active-parent",
          name: "execute",
          arguments: "{}",
        },
        10_001,
      );
      applyUpdate(
        view,
        {
          type: "tool_started",
          prompt_id: "p1",
          parent_tool_call_id: "active-parent",
          tool_call_id: "active-child",
          name: "bash",
          arguments: '{"command":"sleep 1"}',
        },
        10_002,
      );
    });

    const start = performance.now();
    for (let i = 0; i < 500; i++) {
      [state] = produceWithPatches(state, (draft) => {
        applyUpdate(
          draft.bySession[INFO.id],
          {
            type: "tool_progress",
            prompt_id: "p1",
            tool_call_id: "active-child",
            rows: [
              {
                agent_id: "a1",
                title: `进度 ${i}`,
                status: "running",
                elapsed_ms: i * 10,
              },
            ],
          },
          10_010 + i,
        );
      });
    }
    const elapsedMs = performance.now() - start;
    console.info(
      `[bench] 500x nested tool_progress on 1,000-block session: ${elapsedMs.toFixed(2)} ms`,
    );

    const parent = state.bySession[INFO.id].blocks.at(-1) as ToolBlock;
    expect(parent.children[0].progress).toEqual([
      { agent_id: "a1", title: "进度 499", status: "running", elapsed_ms: 4990 },
    ]);
  });

  it("基准：500 次位于 1,000 个后续块之前的嵌套子工具 tool_progress", () => {
    let state = { bySession: { [INFO.id]: createView(INFO) } };
    [state] = produceWithPatches(state, (draft) => {
      const view = draft.bySession[INFO.id];
      applyUpdate(
        view,
        { type: "prompt_started", prompt_id: "p1", model: INFO.model, at_ms: 10_000 },
        10_000,
      );
      applyUpdate(
        view,
        {
          type: "tool_started",
          prompt_id: "p1",
          tool_call_id: "early-parent",
          name: "execute",
          arguments: "{}",
        },
        10_001,
      );
      applyUpdate(
        view,
        {
          type: "tool_started",
          prompt_id: "p1",
          parent_tool_call_id: "early-parent",
          tool_call_id: "early-child",
          name: "bash",
          arguments: '{"command":"long-task"}',
        },
        10_002,
      );
      view.blocks.push(...castDraft(buildLargeSession(1_000).blocks));
    });

    const start = performance.now();
    for (let i = 0; i < 500; i++) {
      [state] = produceWithPatches(state, (draft) => {
        applyUpdate(
          draft.bySession[INFO.id],
          {
            type: "tool_progress",
            prompt_id: "p1",
            tool_call_id: "early-child",
            rows: [
              {
                agent_id: "a1",
                title: `进度 ${i}`,
                status: "running",
                elapsed_ms: i * 10,
              },
            ],
          },
          10_010 + i,
        );
      });
    }
    const elapsedMs = performance.now() - start;
    console.info(
      `[bench] 500x early nested tool_progress behind 1,000 blocks: ${elapsedMs.toFixed(2)} ms`,
    );

    const parent = state.bySession[INFO.id].blocks[0] as ToolBlock;
    expect(parent.children[0].progress).toEqual([
      { agent_id: "a1", title: "进度 499", status: "running", elapsed_ms: 4990 },
    ]);
  });

  it("基准：500 次流式 tool_preview", () => {
    let state = { bySession: { [INFO.id]: buildLargeSession(1_000) } };
    [state] = produceWithPatches(state, (draft) => {
      applyUpdate(
        draft.bySession[INFO.id],
        { type: "prompt_started", prompt_id: "p1", model: INFO.model, at_ms: 10_000 },
        10_000,
      );
    });

    const start = performance.now();
    for (let i = 0; i < 500; i++) {
      [state] = produceWithPatches(state, (draft) => {
        applyUpdate(
          draft.bySession[INFO.id],
          {
            type: "tool_preview",
            prompt_id: "p1",
            preview_id: "prev-1",
            name: "write",
            preview: {
              target: "src/app.ts",
              summary: `写入 ${i}`,
              body: `line ${i}`,
              language: "typescript",
              truncated: false,
            },
          },
          10_010 + i,
        );
      });
    }
    const elapsedMs = performance.now() - start;
    console.info(`[bench] 500x tool_preview on 1,000-block session: ${elapsedMs.toFixed(2)} ms`);

    const preview = state.bySession[INFO.id].blocks.at(-1) as ToolBlock;
    expect(preview.preview?.summary).toBe("写入 499");
  });
});
