import { undo } from "@codemirror/commands";
import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterAll, afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { createPaste, pasteToken } from "@/lib/pastes";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { SessionQueueParams } from "@/protocol/types";
import * as actions from "@/store/actions";
import { useBtw } from "@/store/btw";
import { useComposer } from "@/store/composer";
import { initComposerPersistence } from "@/store/composer-persist";
import { useConnection } from "@/store/connection";
import { clearInputHistory, recordInputHistory } from "@/store/input-history";
import { usePrefs } from "@/store/prefs";
import { attachQueue, useQueue } from "@/store/queue";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { ComposerBar } from "./composer-bar";

vi.mock("@/lib/draft-storage", async (load) => ({
  ...(await load<typeof import("@/lib/draft-storage")>()),
  createIndexedDbDraftBackend: () => ({
    getAll: async () => [],
    get: async () => undefined,
    put: async () => {},
    remove: async () => {},
    markers: async () => [],
    stage: async () => {},
    settle: async () => "done",
  }),
}));

afterAll(() => initComposerPersistence()?.dispose());
const id = "history-session";
const session = {
  id,
  title: "输入历史",
  cwd: "/repo",
  model: "gpt-test",
  engine: "standard",
  engine_locked: false,
  permission: "workspace",
  autonomy: "default",
  plan_active: false,
  created_at_ms: 0,
  updated_at_ms: 0,
} as const;

beforeEach(() => {
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  Element.prototype.scrollIntoView ??= () => {};
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  usePrefs.setState({ loaded: true, historyScope: "workspace" });
  useTranscript.setState({ bySession: { [id]: createView(session) } });
  useConnection.setState({
    commands: ["help", "btw"].map((name) => ({
      name,
      description: name,
      aliases: [],
      params: [],
      usage: "",
      group: "session",
      needsSession: false,
      availableDuringTask: true,
      availableInSide: true,
    })),
  });
  vi.spyOn(actions, "sendPrompt").mockResolvedValue();
  vi.spyOn(actions, "runBash").mockResolvedValue();
});

afterEach(() => {
  cleanup();
  clearInputHistory();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useComposer.getState().dropSession(id);
  useQueue.setState({}, true);
  useConnection.setState({ status: "offline", server: null });
  useSessions.setState({ draftSession: null });
  useTranscript.setState({ bySession: {}, asks: {} });
});

async function mount() {
  const view = render(<ComposerBar sessionId={id} />, { wrapper: TooltipProvider });
  await waitFor(() => expect(view.container.querySelector(".cm-content")).not.toBeNull());
  const content = () => view.container.querySelector(".cm-content") as HTMLElement;
  const editor = () => EditorView.findFromDOM(content()) as EditorView;
  const key = (key: string, modifiers: KeyboardEventInit = {}) =>
    fireEvent.keyDown(content(), { key, ...modifiers });
  const text = () => editor().state.doc.toString();
  const select = (anchor: number, head = anchor) =>
    act(() => editor().dispatch({ selection: { anchor, head } }));
  const set = (text: string) => act(() => useComposer.getState().setText(id, text));
  return { view, key, text, select, set, editor };
}

function setupQueue() {
  useConnection.setState({
    status: "online",
    server: {
      protocol_version: "2",
      server: { name: "core", version: "1" },
      capabilities: { session_queue: true },
    },
  });
  attachQueue(id, { version: 0, items: [] });
  const queue = { version: 1, items: [{ item_id: "q1", shell: false }] };
  let preview = "";
  vi.spyOn(rpc, "call").mockImplementation(async (method, params) => {
    if (method !== "session/queue") throw new Error(method);
    const { command } = params as SessionQueueParams;
    if (command.type === "list") return { queue, previews: [preview] };
    if (command.type !== "write" || command.action.type !== "enqueue")
      throw new Error("预期写入排队消息");
    const [part] = command.action.prompt.input;
    if (part.type === "text") preview = part.text;
    return {
      queue,
      receipt: { request_id: command.request_id, item_id: "q1", change: "enqueue", version: 1 },
    };
  });
}

it.each([
  ["compact", "steer", false],
  ["prompt", "interrupt", true],
  ["prompt", "steer", false],
] as const)("%s 压缩期间按 %s 快捷键只排队", async (kind, runningEnter, queueOnEnter) => {
  setupQueue();
  const prefs = usePrefs.getState();
  usePrefs.setState({ runningEnter, queueOnEnter });
  useTranscript.getState().mutate(id, (view) => {
    view.running = kind === "prompt";
    view.mainOperationId = "op1";
    view.activeOperationId = "op1";
    view.activeOperationKind = kind;
    if (kind === "prompt") view.compactingId = "compact1";
  });
  const { key, set } = await mount();
  set("压缩后发送");
  key("Enter", { ctrlKey: queueOnEnter });
  await waitFor(() => expect(useComposer.getState().pending[id]?.[0]?.text).toBe("压缩后发送"));
  expect(rpc.call).toHaveBeenCalledWith("session/queue", {
    session_id: id,
    command: expect.objectContaining({
      action: expect.objectContaining({ type: "enqueue", target_operation_id: "op1" }),
    }),
  });
  expect(rpc.call).not.toHaveBeenCalledWith("session/steer", expect.anything());
  expect(actions.sendPrompt).not.toHaveBeenCalled();
  act(() =>
    usePrefs.setState({ runningEnter: prefs.runningEnter, queueOnEnter: prefs.queueOnEnter }),
  );
});

it("提交、排队与连续翻阅，回到底部恢复光标、粘贴块和文件，不把附件带进历史", async () => {
  setupQueue();
  const { key, text, select, set, editor } = await mount();
  const draft = {
    text: `解释 #a.txt ${pasteToken("x")}`,
    pastes: [createPaste("x", "段落 #a.txt")],
    files: [{ id: "1", name: "a.txt", path: "/private/path", size: 123 }],
    images: [],
  };
  act(() => useComposer.getState().restore(id, draft));
  key("Enter");
  expect(actions.sendPrompt).toHaveBeenCalledOnce();
  act(() =>
    useTranscript.getState().mutate(id, (view) => {
      view.running = true;
      view.mainOperationId = "op1";
    }),
  );
  set("排队");
  key("Enter", { ctrlKey: true });
  await waitFor(() => expect(useComposer.getState().pending[id]?.[0]?.text).toBe("排队"));
  expect(rpc.call).toHaveBeenCalledWith("session/queue", {
    session_id: id,
    command: expect.objectContaining({
      type: "write",
      expected_version: 0,
      action: expect.objectContaining({ type: "enqueue", target_operation_id: "op1" }),
    }),
  });
  act(() => useComposer.getState().restore(id, draft));
  select(1);
  key("ArrowUp");
  expect(text()).toBe("排队");
  expect(useComposer.getState().drafts[id].files).toEqual([]);
  key("ArrowUp");
  expect(text()).toBe("解释 段落 #a.txt");
  key("ArrowDown");
  expect(text()).toBe("排队");
  key("ArrowDown");
  expect(useComposer.getState().drafts[id]).toBe(draft);
  expect(editor().state.selection.main.head).toBe(1);
  expect(actions.sendPrompt).toHaveBeenCalledOnce();
});

it("多行编辑、选区、修饰键和输入法不触发翻阅，编辑召回文本后退出历史", async () => {
  recordInputHistory("workspace", session.cwd, "上一条");
  const { key, text, select, set, editor } = await mount();
  set("第一行\n第二行");
  select(5);
  key("ArrowUp");
  expect(text()).toBe("第一行\n第二行");
  select(0, 2);
  key("ArrowUp");
  expect(text()).toBe("第一行\n第二行");
  select(0);
  key("ArrowUp", { shiftKey: true });
  key("ArrowUp", { isComposing: true });
  expect(text()).toBe("第一行\n第二行");
  select(0);
  key("ArrowUp");
  expect(text()).toBe("上一条");
  act(() =>
    editor().dispatch(editor().state.replaceSelection("已编辑"), { userEvent: "input.type" }),
  );
  key("ArrowDown");
  expect(text()).toBe("上一条已编辑");
});

it("补全优先，召回的命令不重开菜单；旁路问答不写入历史", async () => {
  vi.spyOn(useBtw.getState(), "ask").mockReturnValue(true);
  const { key, text, set } = await mount();
  set("!pwd");
  key("Enter");
  expect(actions.runBash).toHaveBeenCalledWith(id, "pwd", false);
  set("/");
  key("ArrowUp");
  expect(text()).toBe("/");
  set("/help");
  key("Enter");
  set("/btw 单独提问");
  key("Enter");
  expect(useBtw.getState().ask).toHaveBeenCalledWith(id, "单独提问");
  key("ArrowUp");
  expect(text()).toBe("/help");
  key("ArrowUp");
  expect(text()).toBe("!pwd");
});

it("切换到欢迎页、工作目录或关闭历史时恢复各自草稿，关闭期间的输入不记录", async () => {
  recordInputHistory("workspace", session.cwd, "A");
  recordInputHistory("workspace", "/else", "B");
  const { view, key, text, set } = await mount();
  set("草稿");
  key("ArrowUp");
  expect(text()).toBe("A");
  const draft = { ...session, cwd: "/else", plan: false, fast: false };
  act(() => useSessions.setState({ draftSession: draft }));
  view.rerender(<ComposerBar sessionId="draft-session" inline />);
  expect(useComposer.getState().drafts[id]?.text).toBe("草稿");
  key("ArrowUp");
  expect(text()).toBe("B");
  act(() => useSessions.setState({ draftSession: { ...draft, cwd: session.cwd } }));
  expect(text()).toBe("");
  key("ArrowUp");
  expect(text()).toBe("A");
  act(() => usePrefs.setState({ historyScope: "off" }));
  key("ArrowUp");
  expect(text()).toBe("");
  view.rerender(<ComposerBar sessionId={id} />);
  key("Enter");
  act(() => usePrefs.setState({ historyScope: "global" }));
  key("ArrowUp");
  expect(text()).toBe("B");
});

it("清空时恢复草稿，撤销不复活正在浏览的历史", async () => {
  recordInputHistory("workspace", session.cwd, "B");
  const { editor, key, text } = await mount();
  key("ArrowUp");
  expect(text()).toBe("B");
  act(() => {
    clearInputHistory();
  });
  expect(text()).toBe("");
  act(() => {
    undo(editor());
  });
  expect(text()).toBe("");
});
