import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  artifactKindOf,
  findArtifactContextTitle,
  findSessionArtifactWriteTitle,
  resolveArtifactTitle,
  resolveToolArtifact,
  toolArtifactUri,
} from "@/lib/artifacts";
import { type Block, createView, type ToolBlock } from "@/lib/transcript-model";
import type { SessionInfo, SessionUpdate, SessionUpdateParams } from "@/protocol/types";

const handlers = vi.hoisted(() => new Map<string, Set<(params: SessionUpdateParams) => void>>());

vi.mock("@/protocol/client", () => ({
  rpc: {
    on: (name: string, handler: (params: SessionUpdateParams) => void) => {
      let set = handlers.get(name);
      if (!set) {
        set = new Set();
        handlers.set(name, set);
      }
      set.add(handler);
      return () => {
        set.delete(handler);
      };
    },
    onRequest: vi.fn(),
    call: vi.fn(async () => ({})),
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

vi.mock("./prefs", () => ({
  usePrefs: {
    getState: () => ({ workspaces: [], permission: "full", set: vi.fn() }),
    subscribe: vi.fn(),
  },
}));

import { resetSubscriptionsForTest } from "./subscriptions";
import { flushDeltas, type TranscriptState, useTranscript } from "./transcript";

const SESSION_ID = "ses-artifact-index";
const SESSION_INFO: SessionInfo = {
  id: SESSION_ID,
  title: "Artifact Title Index Test",
  model: "claude-sonnet-4",
  permission: "workspace",
  engine: "standard",
  autonomy: "default",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  cwd: "/workspace/demo",
  created_at_ms: 1000,
  updated_at_ms: 1000,
};

let seq = 1;

function emitUpdate(update: SessionUpdate, sessionId = SESSION_ID): void {
  const listeners = handlers.get("session/update");
  if (!listeners || listeners.size === 0) throw new Error("missing session/update handler");
  const payload: SessionUpdateParams = {
    session_id: sessionId,
    subscription_id: `sub-${sessionId}`,
    epoch: 1,
    seq: seq++,
    update,
  };
  for (const listener of listeners) listener(payload);
}

function makeToolBlock(overrides: Partial<ToolBlock> & { id: string; name: string }): ToolBlock {
  return {
    kind: "tool",
    toolCallId: overrides.toolCallId ?? overrides.id,
    arguments: "{}",
    status: "completed",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    ...overrides,
  };
}

function assertParityWithScanners(sessionId: string, uris: readonly string[]): void {
  const state = useTranscript.getState();
  const blocks = state.bySession[sessionId]?.blocks;
  const index = state.artifactTitles[sessionId] ?? {};
  for (const uri of uris) {
    const kind = artifactKindOf(uri);
    if (!kind || kind === "plan") continue;
    const expectedCtx = findArtifactContextTitle(blocks, uri, kind);
    const expectedWrite = findSessionArtifactWriteTitle(blocks, uri);
    expect(index[uri]?.widgetFenceTitle).toBe(expectedCtx.widgetFenceTitle);
    expect(index[uri]?.linkLabel).toBe(expectedCtx.linkLabel);
    expect(index[uri]?.writeTitle).toBe(expectedWrite);
  }
}

beforeEach(() => {
  seq = 1;
  resetSubscriptionsForTest();
  useTranscript.setState({ bySession: {}, activity: {}, permissions: {}, asks: {} });
});

afterEach(() => {
  flushDeltas();
  useTranscript.setState({ bySession: {}, activity: {}, permissions: {}, asks: {} });
  vi.restoreAllMocks();
});

describe("transcript store 增量 artifact 标题索引", () => {
  it("准确提取小部件围栏、草图围栏、Markdown 链接与 write 工具标题并保持优先级一致", () => {
    const widgetUri = "artifact://widgets/sales-chart.html";
    const sketchUri = "artifact://sketches/arch-flow.json";
    const docUri = "artifact://artifacts/release-notes.md";

    useTranscript.getState().ensureView(SESSION_INFO);
    useTranscript.getState().mutate(SESSION_ID, (view) => {
      view.blocks.push(
        makeToolBlock({
          id: "t-write-widget",
          name: "write",
          arguments: JSON.stringify({
            path: widgetUri,
            content: "<!doctype html><html><head><title>销售趋势仪表盘</title></head></html>",
          }),
        }),
        makeToolBlock({
          id: "t-write-sketch",
          name: "write",
          arguments: JSON.stringify({
            path: sketchUri,
            content: JSON.stringify({ title: "系统架构草图", elements: [] }),
          }),
        }),
        makeToolBlock({
          id: "t-write-doc",
          name: "write",
          arguments: JSON.stringify({
            path: docUri,
            content: "# 发布说明 v2.0\n\n详细变更",
          }),
        }),
        {
          kind: "text",
          id: "txt-1",
          text: [
            `~~~widget src="${widgetUri}" title="季度营收总览"`,
            "<div>preview</div>",
            "~~~",
            `\`\`\`sketch src="${sketchUri}" title="服务拓扑画板"`,
            "{}",
            "```",
            `详见 [二季度发版说明](${docUri}) 与 [查看](${widgetUri})。`,
          ].join("\n"),
        },
      );
    });

    assertParityWithScanners(SESSION_ID, [widgetUri, sketchUri, docUri]);

    const titles = useTranscript.getState().artifactTitles[SESSION_ID];
    expect(titles[widgetUri]).toEqual({
      widgetFenceTitle: "季度营收总览",
      writeTitle: "销售趋势仪表盘",
    });
    expect(titles[sketchUri]).toEqual({
      widgetFenceTitle: "服务拓扑画板",
      writeTitle: "系统架构草图",
    });
    expect(titles[docUri]).toEqual({
      linkLabel: "二季度发版说明",
      writeTitle: "发布说明 v2.0",
    });

    // 验证与 resolveArtifactTitle / resolveToolArtifact 完全一致
    expect(
      resolveArtifactTitle({
        uri: widgetUri,
        widgetFenceTitle: titles[widgetUri]?.widgetFenceTitle,
        backendTitle: titles[widgetUri]?.writeTitle,
        linkLabel: titles[widgetUri]?.linkLabel,
      }),
    ).toBe("季度营收总览");

    const editTool = makeToolBlock({
      id: "t-edit-doc",
      name: "edit",
      arguments: JSON.stringify({ path: docUri }),
    });
    const indexedToolInfo = resolveToolArtifact(editTool, {
      fenceTitle: titles[docUri]?.widgetFenceTitle,
      linkLabel: titles[docUri]?.linkLabel,
      priorWriteTitle: titles[docUri]?.writeTitle,
    });
    const scannedToolInfo = resolveToolArtifact(editTool, {
      blocks: useTranscript.getState().bySession[SESSION_ID].blocks,
    });
    expect(indexedToolInfo).toEqual(scannedToolInfo);
  });

  it("支持嵌套 tool.children 写入、多块最后写入优先与尾部标题撤销回退", () => {
    const uri = "artifact://artifacts/report.md";
    useTranscript.getState().ensureView(SESSION_INFO);

    // 1. 嵌套子工具写入（含两层嵌套，后写覆盖前写）
    useTranscript.getState().mutate(SESSION_ID, (view) => {
      view.blocks.push(
        makeToolBlock({
          id: "t-exec",
          name: "execute",
          children: [
            makeToolBlock({
              id: "t-child-1",
              name: "write",
              arguments: JSON.stringify({ path: uri, content: "# 初稿报告\n" }),
            }),
            makeToolBlock({
              id: "t-child-2",
              name: "execute",
              children: [
                makeToolBlock({
                  id: "t-grandchild",
                  name: "write",
                  arguments: JSON.stringify({ path: uri, content: "# 终稿报告\n" }),
                }),
              ],
            }),
          ],
        }),
        {
          kind: "text",
          id: "txt-link-1",
          text: `先看 [初版链接](${uri})`,
        },
        {
          kind: "text",
          id: "txt-link-2",
          text: `再看 [最终链接](${uri})`,
        },
      );
    });

    assertParityWithScanners(SESSION_ID, [uri]);
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uri]).toEqual({
      writeTitle: "终稿报告",
      linkLabel: "最终链接",
    });

    // 2. 尾部块编辑后不再包含链接，应自动回退到前一块的链接标题
    useTranscript.getState().mutate(SESSION_ID, (view) => {
      const last = view.blocks[view.blocks.length - 1];
      if (last?.kind === "text") {
        last.text = "不再包含链接";
      }
    });

    assertParityWithScanners(SESSION_ID, [uri]);
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uri]).toEqual({
      writeTitle: "终稿报告",
      linkLabel: "初版链接",
    });
  });

  it("正确处理 prompt_rewound 回滚、较早历史前置与会话丢弃", () => {
    const uriA = "artifact://artifacts/older.md";
    const uriB = "artifact://widgets/rewound.html";

    useTranscript.getState().ensureView(SESSION_INFO);
    // 第一轮（保留）
    useTranscript.getState().mutate(SESSION_ID, (view) => {
      view.blocks.push({
        kind: "text",
        id: "txt-keep",
        text: `保留链接 [旧版报告](${uriA})`,
      });
    });

    // 第二轮（随后被 prompt_rewound 回滚）
    emitUpdate({ type: "prompt_started", prompt_id: "p-2", model: "claude-sonnet-4", at_ms: 2000 });
    emitUpdate({
      type: "tool_finished",
      prompt_id: "p-2",
      tool_call_id: "w-rewind",
      name: "write",
      arguments: JSON.stringify({
        path: uriB,
        content: "<html><title>将被回滚的组件</title></html>",
      }),
      status: "completed",
      result: { tool_call_id: "w-rewind", content: "ok", is_error: false, images: [] },
      duration_ms: 5,
    });
    emitUpdate({
      type: "assistant_delta",
      prompt_id: "p-2",
      delta: {
        type: "text",
        delta: `覆盖链接 [新版报告](${uriA})\n\`\`\`widget src="${uriB}" title="回滚围栏"\n<div/>\n\`\`\``,
      },
    });
    flushDeltas();

    assertParityWithScanners(SESSION_ID, [uriA, uriB]);
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriA]?.linkLabel).toBe("新版报告");
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriB]).toEqual({
      widgetFenceTitle: "回滚围栏",
      writeTitle: "将被回滚的组件",
    });

    // 触发 prompt_rewound 回滚当前轮
    emitUpdate({ type: "prompt_rewound", replayed_tools: false });
    assertParityWithScanners(SESSION_ID, [uriA, uriB]);
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriA]?.linkLabel).toBe("旧版报告");
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriB]).toBeUndefined();

    // 较早历史分页前置：较早页中的旧标题不应覆盖较新块，较早页独有的标题应补入
    const uriOlderOnly = "artifact://artifacts/archive.md";
    useTranscript.getState().mutate(SESSION_ID, (view) => {
      const olderBlocks: Block[] = [
        {
          kind: "text",
          id: "txt-older-1",
          text: `早期提及 [更早报告](${uriA}) 和 [历史归档](${uriOlderOnly})`,
        },
      ];
      view.blocks = [...olderBlocks, ...view.blocks];
    });
    assertParityWithScanners(SESSION_ID, [uriA, uriOlderOnly]);
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriA]?.linkLabel).toBe("旧版报告");
    expect(useTranscript.getState().artifactTitles[SESSION_ID][uriOlderOnly]?.linkLabel).toBe(
      "历史归档",
    );

    // 会话丢弃：彻底清理索引避免残留
    useTranscript.getState().drop(SESSION_ID);
    expect(useTranscript.getState().artifactTitles[SESSION_ID]).toBeUndefined();
  });

  it("在流式增量与其他 URI 更新时保持未变更 URI 条目的结构共享", () => {
    const uri1 = "artifact://widgets/panel-a.html";
    const uri2 = "artifact://artifacts/notes-b.md";

    const view = createView(SESSION_INFO);
    view.running = true;
    view.live = {
      promptId: "p-share",
      model: SESSION_INFO.model,
      startedAt: 1000,
      generationBlockIds: [],
      batchOf: {},
    };
    view.blocks = [
      makeToolBlock({
        id: "t-w1",
        name: "write",
        arguments: JSON.stringify({ path: uri1, content: "<title>面板 A</title>" }),
      }),
    ];
    useTranscript.setState({ bySession: { [SESSION_ID]: view } });

    const initialMap = useTranscript.getState().artifactTitles[SESSION_ID];
    const initialEntry1 = initialMap[uri1];
    expect(initialEntry1).toEqual({ writeTitle: "面板 A" });

    // 派发无关文本流式增量：整个会话索引引用保持不变
    emitUpdate({
      type: "assistant_delta",
      prompt_id: "p-share",
      delta: { type: "text", delta: "正在分析数据，不涉及任何工件链接……" },
    });
    flushDeltas();
    expect(useTranscript.getState().artifactTitles[SESSION_ID]).toBe(initialMap);

    // 追加另一 URI 的链接：uri1 条目引用保持严格相等（Object.is）
    emitUpdate({
      type: "assistant_delta",
      prompt_id: "p-share",
      delta: { type: "text", delta: `\n查看 [笔记 B](${uri2})` },
    });
    flushDeltas();
    const updatedMap = useTranscript.getState().artifactTitles[SESSION_ID];
    expect(updatedMap[uri1]).toBe(initialEntry1);
    expect(updatedMap[uri2]).toEqual({ linkLabel: "笔记 B" });
  });

  it("流式基准测试：100 次工具调用 + 10 个已挂载 artifact 消费方 + 60 次文本增量，零 JSON.parse 且选择器耗时降低一个数量级以上", () => {
    const ARTIFACT_CONSUMERS = 10;
    const TOOL_COUNT = 100;
    const STREAM_FLUSHES = 60;

    const consumerUris = Array.from({ length: ARTIFACT_CONSUMERS }, (_, i) =>
      i % 2 === 0 ? `artifact://widgets/widget-${i}.html` : `artifact://artifacts/doc-${i}.md`,
    );

    const blocks: Block[] = [];
    for (let i = 0; i < TOOL_COUNT; i++) {
      if (i < ARTIFACT_CONSUMERS) {
        const uri = consumerUris[i];
        const content = uri.endsWith(".html")
          ? `<!doctype html><html><head><title>Widget Title ${i}</title></head><body>ok</body></html>`
          : `# Document Title ${i}\n\nbody`;
        blocks.push(
          makeToolBlock({
            id: `tool-${i}`,
            name: "write",
            arguments: JSON.stringify({ path: uri, content }),
          }),
        );
      } else {
        const kind = i % 3;
        blocks.push(
          makeToolBlock({
            id: `tool-${i}`,
            name: kind === 0 ? "read" : kind === 1 ? "edit" : "write",
            arguments: JSON.stringify({
              path: `src/module-${i}.ts`,
              content: `export const value${i} = ${i};\n`.repeat(10),
            }),
          }),
        );
      }
    }
    blocks.push({
      kind: "text",
      id: "txt-context",
      text: consumerUris
        .map((uri, i) =>
          uri.endsWith(".html")
            ? `\`\`\`widget src="${uri}" title="Fence Widget ${i}"\n<div/>\n\`\`\``
            : `参考 [链接文档 ${i}](${uri})`,
        )
        .join("\n"),
    });

    const view = createView(SESSION_INFO);
    view.running = true;
    view.live = {
      promptId: "p-bench",
      model: SESSION_INFO.model,
      startedAt: 1000,
      generationBlockIds: [],
      batchOf: {},
    };
    view.blocks = blocks;
    useTranscript.setState({ bySession: { [SESSION_ID]: view } });

    // 模拟改动前的未索引扫描型选择器（每次刷新对全部消费方重复扫描块并解析工具 JSON）
    const legacyScanWriteTitle = (allBlocks: readonly Block[] | undefined, uri: string) => {
      if (!allBlocks) return undefined;
      let found: string | undefined;
      const visit = (tools: readonly ToolBlock[]) => {
        for (const tool of tools) {
          if (tool.name === "write" && toolArtifactUri(tool) === uri) {
            const parsed = JSON.parse(tool.arguments) as { content?: string };
            if (parsed.content) found = parsed.content.slice(0, 32);
          }
          if (tool.children.length > 0) visit(tool.children);
        }
      };
      for (const block of allBlocks) {
        if (block.kind === "tool") visit([block]);
      }
      return found;
    };

    const runLegacySelectors = (state: TranscriptState): number => {
      let nonEmpty = 0;
      const sessionBlocks = state.bySession[SESSION_ID]?.blocks;
      for (const uri of consumerUris) {
        const kind = artifactKindOf(uri);
        if (!kind || kind === "plan") continue;
        const fence =
          kind === "widget" || kind === "sketch"
            ? findArtifactContextTitle(sessionBlocks, uri, kind).widgetFenceTitle
            : undefined;
        const link = findArtifactContextTitle(sessionBlocks, uri, kind).linkLabel;
        const write = legacyScanWriteTitle(sessionBlocks, uri);
        if (fence || link || write) nonEmpty++;
      }
      return nonEmpty;
    };

    const runIndexedSelectors = (state: TranscriptState): number => {
      let nonEmpty = 0;
      const sessionIndex = state.artifactTitles[SESSION_ID];
      for (const uri of consumerUris) {
        const kind = artifactKindOf(uri);
        if (!kind || kind === "plan") continue;
        const entry = sessionIndex?.[uri];
        const fence = kind === "widget" || kind === "sketch" ? entry?.widgetFenceTitle : undefined;
        const link = entry?.linkLabel;
        const write = entry?.writeTitle;
        if (fence || link || write) nonEmpty++;
      }
      return nonEmpty;
    };

    // 1. 测量改动后：挂载 10 个消费方（30 个索引选择器），派发 60 次流式文本增量
    let indexedSelectorMs = 0;
    let indexedHits = 0;
    const unsubIndexed = useTranscript.subscribe((state) => {
      const t0 = performance.now();
      indexedHits += runIndexedSelectors(state);
      indexedSelectorMs += performance.now() - t0;
    });

    const parseSpy = vi.spyOn(JSON, "parse");
    for (let i = 0; i < STREAM_FLUSHES; i++) {
      emitUpdate({
        type: "assistant_delta",
        prompt_id: "p-bench",
        delta: { type: "text", delta: `流式输出片段 ${i} ` },
      });
      flushDeltas();
    }
    const indexedParseCalls = parseSpy.mock.calls.length;
    unsubIndexed();

    // 2. 测量改动前基线：同样 10 个消费方在 60 次流式刷新中同步执行扫描型选择器
    parseSpy.mockClear();
    let legacySelectorMs = 0;
    let legacyHits = 0;
    const currentState = useTranscript.getState();
    for (let i = 0; i < STREAM_FLUSHES; i++) {
      const t0 = performance.now();
      legacyHits += runLegacySelectors(currentState);
      legacySelectorMs += performance.now() - t0;
    }
    const legacyParseCalls = parseSpy.mock.calls.length;

    expect(indexedHits).toBe(ARTIFACT_CONSUMERS * STREAM_FLUSHES);
    expect(legacyHits).toBe(ARTIFACT_CONSUMERS * STREAM_FLUSHES);
    expect(indexedParseCalls).toBe(0);
    expect(legacyParseCalls).toBeGreaterThan(0);
    // 选择器耗时降低至少一个数量级（>10x）
    expect(legacySelectorMs).toBeGreaterThan(indexedSelectorMs * 10);

    // 3. 额外验证：单次 write 工具变更最多解析 JSON 一次
    parseSpy.mockClear();
    emitUpdate({
      type: "tool_finished",
      prompt_id: "p-bench",
      tool_call_id: "write-new-1",
      name: "write",
      arguments: JSON.stringify({
        path: "artifact://artifacts/new-summary.md",
        content: "# 新增摘要\n",
      }),
      status: "completed",
      result: { tool_call_id: "write-new-1", content: "ok", is_error: false, images: [] },
      duration_ms: 4,
    });
    expect(parseSpy.mock.calls.length).toBeLessThanOrEqual(1);
    expect(
      useTranscript.getState().artifactTitles[SESSION_ID]["artifact://artifacts/new-summary.md"]
        ?.writeTitle,
    ).toBe("新增摘要");
  });
});
