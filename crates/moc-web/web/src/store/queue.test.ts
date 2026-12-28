import { beforeEach, expect, it, vi } from "vitest";
import {
  type QueueMarker,
  restoreDraftFromStorage,
  sanitizeDraftForStorage,
} from "@/lib/draft-storage";
import { rpc } from "@/protocol/client";
import type { QueueCommand, QueuePrompt } from "@/protocol/types";
import { type Draft, useComposer } from "./composer";
import { useConnection } from "./connection";
import {
  attachQueue,
  draftFromPrompt,
  enqueue,
  manage,
  promptParts,
  steeringAccepted,
  steeringApplied,
  useQueue,
} from "./queue";

const journal = vi.hoisted(() => ({ stage: vi.fn(), settle: vi.fn(), markers: vi.fn() }));
vi.mock("@/lib/draft-storage", async (load) => ({
  ...(await load<typeof import("@/lib/draft-storage")>()),
  createIndexedDbDraftBackend: () => journal,
}));
vi.mock("./composer-persist", () => ({
  initComposerPersistence: () => ({
    ready: Promise.resolve(),
    stage: (_sid: string, _draft: Draft, write: () => Promise<void>) => write(),
    replaceLocal: (sid: string, draft: Draft) => useComposer.getState().restore(sid, draft),
  }),
}));
vi.mock("@/protocol/client", () => ({ rpc: { call: vi.fn() } }));
vi.mock("./subscriptions", () => ({ isSessionSyncing: () => false }));
vi.mock("./transcript", () => ({ useTranscript: { getState: () => ({ bySession: {} }) } }));
vi.mock("./connection", async () => ({
  useConnection: (await import("zustand")).create(() => ({})),
}));
const sid = "ses_q";
const queue = { version: 5, items: [] };
const prompt: QueuePrompt = {
  mode: "ask",
  input: [
    { type: "text", text: "!echo example" },
    { type: "file", name: "文档.txt", path: "/tmp/文档.txt" },
    { type: "image", source: { Url: "https://example.invalid/shot" }, detail: "high" },
    { type: "text", text: "\n说明" },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  journal.markers.mockResolvedValue([]);
  journal.settle.mockResolvedValue("done");
  useConnection.setState({
    status: "online",
    server: {
      protocol_version: "2",
      server: { name: "core", version: "1" },
      capabilities: { session_queue: true },
    },
  });
  useComposer.setState({ drafts: {}, pending: {} });
  useQueue.setState({ [sid]: { queue } }, true);
});

it("取回后刷新保留文件路径、图片参数、次序和只读模式", () => {
  const draft = draftFromPrompt(prompt);
  const restored = restoreDraftFromStorage(sanitizeDraftForStorage(sid, draft));
  expect(restored?.prompt?.mode).toBe("ask");
  expect(restored && promptParts(restored, restored.text)).toEqual(prompt.input);
});

it("暂存失败不发请求；非空编辑器不撤回", async () => {
  const source = draftFromPrompt(prompt);
  useComposer.getState().restore(sid, source);
  journal.stage.mockRejectedValue(new Error("配额不足"));
  await enqueue(sid, "op", prompt, source);
  await manage(sid, { kind: "queue", key: "q", ...source }, "edit");
  expect(rpc.call).not.toHaveBeenCalled();
  expect(useComposer.getState().drafts[sid]).toBe(source);
});

it("未送达只保留未确认副本；刷新后凭回执消除已消费项，不覆盖新输入", async () => {
  const source = draftFromPrompt(prompt);
  useComposer.getState().restore(sid, source);
  const calls: QueueCommand[] = [];
  let accepted = false;
  vi.mocked(rpc.call).mockImplementation(async (_method, params) => {
    const { command } = params as { command: QueueCommand };
    calls.push(command);
    if (command.type === "write") throw new Error("断线");
    return {
      queue,
      receipt:
        accepted && command.type === "receipt"
          ? { request_id: command.request_id, item_id: "consumed" }
          : null,
    };
  });
  await enqueue(sid, "original", prompt, source);
  const marker = journal.stage.mock.calls[0][0] as QueueMarker;
  expect(calls).toMatchObject([
    { type: "write", expected_version: 5, action: { target_operation_id: "original" } },
    { type: "receipt", request_id: marker.requestId },
  ]);
  expect(useComposer.getState().pending[sid]).toMatchObject([
    { local: "unknown", key: marker.requestId },
  ]);
  expect(useComposer.getState().drafts[sid].text).toBe("");
  useComposer.getState().setText(sid, "新输入");
  journal.markers.mockResolvedValue([marker]);
  accepted = true;
  attachQueue(sid, queue);
  await vi.waitFor(() => expect(useComposer.getState().pending[sid]).toEqual([]));
  expect(journal.settle).toHaveBeenCalledWith(marker, false, false);
  expect(calls.map((c) => c.type)).toEqual(["write", "receipt", "receipt"]);
  expect(useComposer.getState().drafts[sid].text).toBe("新输入");
});

it("应用事件早于补充回执，只能认领同操作的同一 ID", () => {
  const item = {
    key: "local",
    kind: "steer" as const,
    targetOperationId: "op",
    ...draftFromPrompt(prompt),
  };
  useComposer.getState().pushPending(sid, item);
  steeringApplied(sid, "op", 5);
  steeringApplied(sid, "other", 6);
  steeringAccepted(sid, item, 6);
  expect(useComposer.getState().pending[sid]).toHaveLength(1);
  steeringApplied(sid, "op", 6);
  expect(useComposer.getState().pending[sid]).toEqual([]);
});
