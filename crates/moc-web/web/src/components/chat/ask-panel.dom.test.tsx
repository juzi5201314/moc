import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { toast } from "sonner";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createEmptyDocument } from "@/components/sketch/types";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { createView } from "@/lib/transcript-model";
import { rpc } from "@/protocol/client";
import type { AskParams, SessionInfo } from "@/protocol/types";
import * as actions from "@/store/actions";
import { buildAskResult, useAsk } from "@/store/ask";
import { askDraftKey, useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { usePrefs } from "@/store/prefs";
import * as queue from "@/store/queue";
import { useSketchModal } from "@/store/sketch";
import * as transcript from "@/store/transcript";
import { useTranscript } from "@/store/transcript";
import { ComposerBar } from "./composer-bar";

const SESSION_ID = "ask-session";

function sessionInfo(): SessionInfo {
  return {
    id: SESSION_ID,
    title: "Ask test",
    cwd: "/tmp/demo",
    model: "gpt-test",
    engine: "standard",
    engine_locked: false,
    permission: "workspace",
    autonomy: "default",
    plan_active: false,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
}

function multiAsk(): AskParams {
  return {
    session_id: SESSION_ID,
    prompt_id: "p1",
    request_id: "req-1",
    questions: [
      {
        id: "mode",
        header: "片段边界",
        question: "默认如何组织视频片段？",
        multi: false,
        recommended: [0],
        options: [
          {
            label: "按任务自动录制",
            description: "每任务一条视频",
            preview: "```\n[Task -> Video]\n```",
          },
          {
            label: "每次脚本独立视频",
            description: "每次脚本一条",
            preview: "```\n[Run -> Video]\n```",
          },
        ],
      },
      {
        id: "deps",
        header: "编码依赖",
        question: "是否接受 FFmpeg？",
        multi: false,
        recommended: [0],
        options: [
          { label: "接受 FFmpeg", description: "复用系统 FFmpeg" },
          { label: "内置编码器", description: "增加包体" },
        ],
      },
    ],
  };
}

beforeEach(() => {
  if (!Element.prototype.scrollIntoView) {
    Element.prototype.scrollIntoView = () => {};
  }
  // jsdom 不实现 Range 几何测量；异步图片读取期间 CodeMirror 会触发布局测量。
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
  useTranscript.setState((state) => ({
    ...state,
    bySession: { ...state.bySession, [SESSION_ID]: createView(sessionInfo()) },
    asks: { ...state.asks, [SESSION_ID]: [] },
  }));
  useConnection.setState((state) => ({
    ...state,
    commands: [
      {
        name: "help",
        description: "Show help",
        aliases: [],
        params: [],
        usage: "",
        group: "session",
        needsSession: false,
        availableDuringTask: true,
        availableInSide: true,
      },
    ],
  }));
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  useAsk.setState({ byRequest: {} });
  useComposer.setState({ drafts: {}, pending: {} });
  useConnection.setState({ config: null });
  useTranscript.setState((state) => {
    const bySession = { ...state.bySession };
    const asks = { ...state.asks };
    delete bySession[SESSION_ID];
    delete asks[SESSION_ID];
    return { ...state, bySession, asks };
  });
});

function mockTouchInput() {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === "(pointer: coarse)",
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  }));
}

it("触屏回车在光标处换行，点击发送才提交完整的多行消息", async () => {
  mockTouchInput();
  const send = vi.spyOn(actions, "sendPrompt").mockResolvedValue(undefined);
  useComposer.getState().setText(SESSION_ID, "第一行第二行");
  const view = render(<ComposerBar sessionId={SESSION_ID} />, { wrapper: TooltipProvider });
  const input = await waitFor(() => {
    const node = view.container.querySelector(".cm-content");
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  const editor = EditorView.findFromDOM(input) as EditorView;
  act(() => editor.dispatch({ selection: { anchor: 3 } }));
  fireEvent.keyDown(input, { key: "Enter" });
  expect(send).not.toHaveBeenCalled();
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("第一行\n第二行");
  expect(editor.state.selection.main.head).toBe(4);
  fireEvent.click(view.getByRole("button", { name: t("cb.send") }));
  expect(send).toHaveBeenCalledExactlyOnceWith(
    SESSION_ID,
    [{ type: "text", text: "第一行\n第二行" }],
    {},
  );
});

it("触屏回车不切换 Ask 题目，也不提交回答", async () => {
  mockTouchInput();
  const request = multiAsk();
  useTranscript.setState({ asks: { [SESSION_ID]: [request] } });
  const key = askDraftKey(request.request_id, "mode");
  useComposer.getState().setText(key, "补充说明");
  const view = render(<ComposerBar sessionId={SESSION_ID} />, { wrapper: TooltipProvider });
  const input = await waitFor(() => {
    const node = view.container.querySelector(".cm-content");
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(useComposer.getState().drafts[key].text).toContain("\n");
  expect(view.container.querySelector(".cm-content")).toBe(input);
});

it("Esc 不终止生成，有草稿时仍可用 Stop 定向停止当前操作", async () => {
  useTranscript.getState().mutate(SESSION_ID, (view) => {
    view.running = true;
    view.activeOperationId = "op-1";
  });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({ cancelled: true });
  const view = render(<ComposerBar sessionId={SESSION_ID} />, { wrapper: TooltipProvider });
  const editor = await waitFor(() => {
    const node = view.container.querySelector(".cm-content");
    expect(node).not.toBeNull();
    return node as HTMLElement;
  });
  fireEvent.keyDown(editor, { key: "Escape" });
  expect(call.mock.calls.some(([method]) => method === "session/cancel")).toBe(false);
  act(() => useComposer.getState().setText(SESSION_ID, "保留草稿"));
  fireEvent.click(view.getByRole("button", { name: "Stop" }));
  expect(call).toHaveBeenCalledWith("session/cancel", {
    session_id: SESSION_ID,
    operation_id: "op-1",
  });
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("保留草稿");
});

it("排队后 Ask 隔离撤销历史，编辑器一次 Esc 收起并恢复待发队列", async () => {
  const request = multiAsk();
  useTranscript.getState().mutate(SESSION_ID, (view) => {
    view.running = true;
  });
  useTranscript.getState().mutate(SESSION_ID, (view) => {
    view.mainOperationId = "op-1";
  });
  const submit = vi.spyOn(queue, "enqueue").mockImplementation(async (sid, _, prompt) => {
    useComposer.getState().restore(sid, { text: "", images: [], files: [] });
    useComposer
      .getState()
      .pushPending(sid, { key: "item-1", kind: "queue", ...queue.draftFromPrompt(prompt) });
    return true;
  });
  useComposer.getState().setText(SESSION_ID, "稍后发送");
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  const editor = () => view.container.querySelector(".cm-content") as HTMLElement;
  await waitFor(() => expect(editor()).toBeTruthy());
  fireEvent.keyDown(editor(), { key: "Enter", ctrlKey: !usePrefs.getState().queueOnEnter });
  expect(submit).toHaveBeenCalledWith(
    SESSION_ID,
    "op-1",
    expect.objectContaining({ input: [{ type: "text", text: "稍后发送" }] }),
    expect.anything(),
    false,
  );
  expect(view.getByText("稍后发送")).toBeTruthy();
  act(() => useTranscript.setState({ asks: { [SESSION_ID]: [request] } }));
  await waitFor(() => expect(view.queryByText("稍后发送")).toBeNull());
  await view.findByRole("button", { name: "Skip" }, { timeout: 5000 });
  act(() => editor().focus());
  fireEvent.keyDown(editor(), { key: "z", code: "KeyZ", keyCode: 90, ctrlKey: true });
  const key = askDraftKey(request.request_id, "mode");
  expect(useComposer.getState().drafts[key]?.text ?? "").toBe("");
  act(() => useComposer.getState().setText(key, "仅用于回答"));
  fireEvent.keyDown(editor(), { key: "Escape" });
  expect(view.container.querySelector('[data-slot="ask-parked"]')).toBeTruthy();
  expect(view.getByText("稍后发送")).toBeTruthy();
  fireEvent.keyDown(editor(), { key: "z", code: "KeyZ", keyCode: 90, ctrlKey: true });
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("");
  fireEvent.click(view.getByRole("button", { name: "Expand" }));
  expect(editor().textContent).toBe("仅用于回答");
  await act(async () => {
    fireEvent.click(view.getByRole("button", { name: "Skip" }));
  });
  expect(view.getByText("稍后发送")).toBeTruthy();
  expect(useComposer.getState().pending[SESSION_ID]).toMatchObject([{ text: "稍后发送" }]);
});

it.each(["普通排队", "/ask !echo example"])("主操作收尾时提交 %s 仍绑定原任务", (text) => {
  useTranscript.getState().mutate(SESSION_ID, (view) => {
    view.mainOperationId = "op-closing";
    view.running = false;
    view.activeOperationId = null;
  });
  useConnection.setState((state) => ({
    commands: [
      ...state.commands,
      {
        ...state.commands[0],
        name: "ask",
        usage: "<question>",
        params: [{ name: "question", required: true, kind: "text", description: "问题" }],
      },
    ],
  }));
  const submit = vi.spyOn(queue, "enqueue").mockResolvedValue(true);
  const direct = vi.spyOn(actions, "sendPrompt");
  useComposer.getState().setText(SESSION_ID, text);
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  fireEvent.keyDown(view.container.querySelector(".cm-content") as HTMLElement, {
    key: "Enter",
    ctrlKey: !usePrefs.getState().queueOnEnter,
  });
  expect(direct).not.toHaveBeenCalled();
  expect(submit.mock.calls[0]?.[1]).toBe("op-closing");
  expect(submit.mock.calls[0]?.[2]).toMatchObject({
    input: [{ type: "text", text: text.replace("/ask ", "") }],
    ...(text.startsWith("/") ? { mode: "ask" } : {}),
  });
});

it("取回的只读提示即使有 Shell 前缀也不改走命令", () => {
  const direct = vi.spyOn(actions, "sendPrompt").mockResolvedValue(undefined);
  const bash = vi.spyOn(actions, "runBash");
  const input = [{ type: "text" as const, text: "!echo example" }];
  useComposer.getState().restore(SESSION_ID, queue.draftFromPrompt({ input, mode: "ask" }));
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  fireEvent.keyDown(view.container.querySelector(".cm-content") as HTMLElement, { key: "Enter" });
  expect(direct).toHaveBeenCalledWith(SESSION_ID, input, { mode: "ask" });
  expect(bash).not.toHaveBeenCalled();
});

it("Ask 等待回执时禁止重复提交，失败保留回答，收起后跳过不会重新展开", async () => {
  const request = multiAsk();
  transcript.hydratePendingInteractions(SESSION_ID, [
    {
      session_id: SESSION_ID,
      source_session_id: SESSION_ID,
      operation_id: "op",
      interaction_id: "interaction",
      created_at_ms: 0,
      payload: { kind: "ask", params: request },
    },
  ]);
  const key = askDraftKey(request.request_id, "deps");
  useComposer.getState().setText(key, "补充答案");
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  fireEvent.click(view.getByRole("button", { name: /按任务自动录制/ }));
  const reply = Promise.withResolvers<unknown>();
  const call = vi.spyOn(rpc, "call").mockReturnValue(reply.promise);
  const submit = view.getByRole("button", { name: "Submit" });
  fireEvent.click(submit);
  fireEvent.click(view.getByRole("button", { name: "Skip" }));
  expect(call).toHaveBeenCalledTimes(1);
  await act(async () => reply.reject(new Error("提交失败")));
  expect(useComposer.getState().drafts[key].text).toBe("补充答案");
  expect(useAsk.getState().byRequest[request.request_id]).toMatchObject({
    index: 1,
    selected: { mode: ["按任务自动录制"] },
  });
  expect((submit as HTMLButtonElement).disabled).toBe(false);
  fireEvent.click(view.getByRole("button", { name: "Collapse" }));
  const skip = Promise.withResolvers<unknown>();
  call.mockReturnValue(skip.promise);
  fireEvent.click(view.getByRole("button", { name: "Skip" }));
  expect(call).toHaveBeenLastCalledWith(
    "session/interaction_reply",
    expect.objectContaining({ resolution: { status: "dismissed" } }),
  );
  expect(view.container.querySelector('[data-slot="ask-parked"]')).toBeTruthy();
  await act(async () => skip.resolve({ settled: true }));
  expect(useTranscript.getState().asks[SESSION_ID]).toEqual([]);
  expect(useComposer.getState().drafts[key]).toBeUndefined();
  expect(useAsk.getState().byRequest[request.request_id]).toBeUndefined();
});

it("多题单选自动推进、按题隔离补充草稿并强校验全题后带附件提交", () => {
  const request = multiAsk();
  // 预先放一条普通会话草稿，验证 Ask 全程不破坏它。
  useComposer.getState().setText(SESSION_ID, "普通消息草稿");
  useTranscript.setState((state) => ({
    ...state,
    asks: { ...state.asks, [SESSION_ID]: [request] },
  }));

  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );

  // 第 1 题默认展示推荐项预览，悬停第 2 选项实时切换预览。
  expect(view.container.querySelector('[data-slot="ask-preview"]')?.textContent).toContain(
    "Task -> Video",
  );
  fireEvent.mouseEnter(view.getByRole("button", { name: /每次脚本独立视频/ }));
  expect(view.container.querySelector('[data-slot="ask-preview"]')?.textContent).toContain(
    "Run -> Video",
  );

  // 未选任何选项时输入框提示为自定义回答；切回第 1 题（已选选项）后切换为已选项补充说明。
  expect(view.container.querySelector(".cm-placeholder")?.textContent).toBe(
    t("req.custom_composer"),
  );

  // 第 1 题输入框为空，点击单选项后自动推进到第 2 题。
  fireEvent.click(view.getByRole("button", { name: /按任务自动录制/ }));
  expect(view.getByText("是否接受 FFmpeg？")).toBeTruthy();
  expect(view.container.querySelector(".cm-placeholder")?.textContent).toBe(
    t("req.custom_composer"),
  );

  // 第 2 题尚未作答，Submit 按钮禁用。
  const submitBefore = view.getByRole("button", { name: "Submit" }) as HTMLButtonElement;
  expect(submitBefore.disabled).toBe(true);

  // 为第 2 题附加图片与补充说明（仅靠补充与图片也算已答），并屏蔽 `!` bash 与 `/` 命令。
  const q2Key = askDraftKey(request.request_id, "deps");
  act(() => {
    useComposer.getState().setText(q2Key, "/help !echo 多行\n补充 #1");
    useComposer.getState().addImage(q2Key, {
      id: "img-1",
      name: "ref.png",
      source: { Base64: { media_type: "image/png", data: "AAAA" } },
    });
    useComposer.getState().addFile(q2Key, {
      id: "file-1",
      name: "spec.md",
      size: 128,
      path: "/tmp/demo/spec.md",
    });
  });
  expect(view.queryByText(/Run command/)).toBeNull();
  expect(view.queryByRole("listbox")).toBeNull();

  // 现在两题均已答，Submit 启用。
  const submitAfter = view.getByRole("button", { name: "Submit" }) as HTMLButtonElement;
  expect(submitAfter.disabled).toBe(false);

  // 切回第 1 题（已有选中项且草稿为空）：占位切换为已选项补充说明；取消选中后恢复自定义回答提示。
  fireEvent.click(view.getByRole("tab", { name: /片段边界/ }));
  expect(view.container.querySelector(".cm-placeholder")?.textContent).toBe(
    t("req.other_composer"),
  );
  fireEvent.click(view.getByRole("button", { name: /按任务自动录制/ }));
  expect(view.container.querySelector(".cm-placeholder")?.textContent).toBe(
    t("req.custom_composer"),
  );
  // 补文字后点选单选项不再抢跳。
  act(() => {
    useComposer.getState().setText(askDraftKey(request.request_id, "mode"), "补充细节");
  });
  fireEvent.click(view.getByRole("button", { name: /每次脚本独立视频/ }));
  expect(view.getByText("默认如何组织视频片段？")).toBeTruthy();

  // 展开态与收起态右侧按钮顺序保持一致：[Skip] 在前、[Collapse/Expand] 在最右，且不再出现 Resume。
  const expandedActions = Array.from(
    view.container.querySelectorAll('[data-slot="ask-header-actions"] button'),
  ).map((button) => button.getAttribute("aria-label") ?? button.textContent?.trim());
  expect(expandedActions).toEqual(["Skip", "Collapse"]);

  // 收起 Ask 后恢复普通聊天草稿，再通过同位置 Expand 按钮展开仍保留两题进度。
  fireEvent.click(view.getByRole("button", { name: "Collapse" }));
  expect(view.queryByRole("button", { name: "Resume" })).toBeNull();
  const collapsedActions = Array.from(
    view.container.querySelectorAll('[data-slot="ask-header-actions"] button'),
  ).map((button) => button.getAttribute("aria-label") ?? button.textContent?.trim());
  expect(collapsedActions).toEqual(["Skip", "Expand"]);
  expect(view.container.querySelector(".cm-content")?.textContent).toContain("普通消息草稿");

  fireEvent.click(view.getByRole("button", { name: "Expand" }));
  expect(view.container.querySelector(".cm-content")?.textContent).toContain("补充细节");

  // 校验待提交载荷：第 1 题含新选选项与补充，第 2 题含多行正文、图片与文件引用。
  const payload = buildAskResult(
    request,
    useAsk.getState().byRequest[request.request_id]?.selected ?? {},
    useComposer.getState().drafts,
  );
  expect(payload).toEqual({
    answers: [
      { id: "mode", selected: ["每次脚本独立视频"], custom: "补充细节" },
      {
        id: "deps",
        selected: [],
        custom: "/help !echo 多行\n补充 #1",
        attachments: [
          { type: "image", source: { Base64: { media_type: "image/png", data: "AAAA" } } },
          { type: "file", path: "/tmp/demo/spec.md", name: "spec.md" },
        ],
      },
    ],
  });

  // 提交后清理 Ask 状态与按题草稿，普通会话草稿完好无损。
  fireEvent.click(view.getByRole("button", { name: "Submit" }));
  expect(useTranscript.getState().asks[SESSION_ID]).toEqual([]);
  expect(useAsk.getState().byRequest[request.request_id]).toBeUndefined();
  expect(useComposer.getState().drafts[q2Key]).toBeUndefined();
  expect(useComposer.getState().drafts[SESSION_ID]?.text).toBe("普通消息草稿");
});

it.each([
  { mode: "不编辑", edited: undefined },
  { mode: "修改全文", edited: "  修改😀\n\t第二行 [paste#untouched]\n " },
  { mode: "清空全文", edited: "" },
])("大文本粘贴$mode后发送当前内容，预览同步且不影响图片序号", ({ edited }) => {
  const send = vi.spyOn(actions, "sendPrompt").mockResolvedValue(undefined);
  const original = "  第一行\r\n第二行\r\n第三行\r\n最后一行  ";
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  const editor = view.container.querySelector(".cm-content") as HTMLElement;
  fireEvent.paste(editor, {
    clipboardData: {
      getData: (type: string) => (type === "text/plain" ? original : ""),
      files: [],
    },
  });
  expect(editor.textContent).toBe("#1");
  expect(view.getByRole("button", { name: "Pasted text #1" })).toBeTruthy();
  act(() =>
    useComposer.getState().addImage(SESSION_ID, {
      id: "photo",
      name: "photo.png",
      source: { Url: "data:image/png;base64,AAAA" },
    }),
  );
  expect(editor.textContent).toBe("#2");
  const trigger = view.getByRole("button", { name: "Pasted text #2" });
  fireEvent.click(trigger);
  const preview = view.getByRole("textbox", { name: "Pasted text #2" }) as HTMLTextAreaElement;
  expect(preview.value).toBe(original.replaceAll("\r\n", "\n"));
  expect(preview.readOnly).toBe(false);
  expect(document.activeElement).toBe(view.getByRole("dialog"));
  const draftBefore = useComposer.getState().drafts[SESSION_ID];
  // 只查看预览不触发 textarea 的换行归一化，发送时仍保留原文。
  expect(draftBefore.pastes?.[0].content).toBe(original);
  if (edited !== undefined) {
    fireEvent.change(preview, { target: { value: edited } });
    const draft = useComposer.getState().drafts[SESSION_ID];
    expect(draft.text).toBe(draftBefore.text);
    expect(draft.images).toBe(draftBefore.images);
    expect(draft.pastes?.[0]).toMatchObject({
      id: draftBefore.pastes?.[0].id,
      content: edited,
      lines: edited ? 3 : 1,
      characters: edited ? 30 : 0,
      preview: edited,
    });
    expect(trigger.textContent).toContain(edited);
    expect(view.getByRole("dialog").textContent).toContain(
      edited ? "3 lines · 30 chars" : "1 lines · 0 chars",
    );
    fireEvent.click(view.getByRole("button", { name: "Close" }));
    fireEvent.click(trigger);
    expect(
      (view.getByRole("textbox", { name: "Pasted text #2" }) as HTMLTextAreaElement).value,
    ).toBe(edited);
  }
  fireEvent.click(view.getByRole("button", { name: "Close" }));
  fireEvent.keyDown(editor, { key: "Enter", code: "Enter" });
  const sent = edited ?? original;
  expect(send).toHaveBeenCalledWith(
    SESSION_ID,
    [
      ...(sent ? [{ type: "text", text: sent }] : []),
      { type: "image", number: 1, source: { Url: "data:image/png;base64,AAAA" } },
    ],
    {},
  );
  expect(useComposer.getState().drafts[SESSION_ID]?.text).toBe("");
});

it("已有两张历史图片时，下一条消息从 #3 开始，历史引用不变", () => {
  const send = vi.spyOn(actions, "sendPrompt").mockResolvedValue(undefined);
  useTranscript.getState().mutate(SESSION_ID, (view) => {
    view.userImageCount = 2;
  });
  const composer = useComposer.getState();
  const source = { Url: "data:image/png;base64,AAAA" };
  composer.addImage(SESSION_ID, { id: "next", name: "next.png", source }, 2);
  composer.setText(SESSION_ID, "比较 #1 和 #3");
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  expect(view.getAllByText("#3").length).toBeGreaterThan(1);
  fireEvent.click(view.getByRole("button", { name: t("cb.send") }));
  expect(send).toHaveBeenCalledWith(
    SESSION_ID,
    [
      { type: "text", text: "比较 #1 和 #3" },
      { type: "image", number: 3, source },
    ],
    {},
  );
});

it("Ask 补充文本引用隔离保存，删除后不带入回答", () => {
  const request = multiAsk();
  useTranscript.setState((state) => ({ asks: { ...state.asks, [SESSION_ID]: [request] } }));
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  const original = "一\n二\n三\n四\n";
  const editor = view.container.querySelector(".cm-content") as HTMLElement;
  fireEvent.paste(editor, {
    clipboardData: {
      getData: (type: string) => (type === "text/plain" ? original : ""),
      files: [],
    },
  });
  expect(buildAskResult(request, {}, useComposer.getState().drafts).answers[0].custom).toBe(
    original,
  );
  expect(useComposer.getState().drafts[SESSION_ID]).toBeUndefined();
  fireEvent.click(view.getByRole("button", { name: "Pasted text #1" }));
  fireEvent.change(view.getByRole("textbox", { name: "Pasted text #1" }), {
    target: { value: "修改后的补充\n保留尾部空格 " },
  });
  fireEvent.click(view.getByRole("button", { name: "Close" }));
  expect(buildAskResult(request, {}, useComposer.getState().drafts).answers[0].custom).toBe(
    "修改后的补充\n保留尾部空格 ",
  );
  expect(useComposer.getState().drafts[SESSION_ID]).toBeUndefined();
  fireEvent.click(view.getByRole("button", { name: "Remove #1" }));
  expect(
    buildAskResult(request, {}, useComposer.getState().drafts).answers[0].custom,
  ).toBeUndefined();
  expect(view.queryByRole("button", { name: "Pasted text #1" })).toBeNull();
});

it.each([false, true])("纯文本模型发送时保留图片，附带文字：%s", async (withText) => {
  const send = vi.spyOn(actions, "sendPrompt").mockResolvedValue(undefined);
  const warning = vi.spyOn(toast, "warning").mockReturnValue("warning");
  const setImageSupport = (supported: boolean) =>
    useConnection.setState({
      config: {
        cwd: "/tmp/demo",
        agents: [],
        default_model: "gpt-test",
        models: [
          {
            id: "gpt-test",
            display_name: "测试模型",
            inputs: supported ? ["text", "image"] : ["text"],
          },
        ],
      },
    });
  setImageSupport(false);
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  const editor = view.container.querySelector(".cm-content") as HTMLElement;
  // 纯文本模型下粘贴仍建立图片草稿，不上传为普通文件。
  fireEvent.paste(editor, {
    clipboardData: {
      getData: () => "",
      files: [new File(["image"], "shot.png", { type: "image/png" })],
    },
  });
  await waitFor(() => expect(useComposer.getState().drafts[SESSION_ID]?.images).toHaveLength(1));
  const image = useComposer.getState().drafts[SESSION_ID].images[0];
  expect(useComposer.getState().drafts[SESSION_ID].files).toEqual([]);
  expect(view.getByRole("alert").textContent).toBe(t("cb.images_disabled"));
  expect(view.getByRole("alert").className).toContain("bg-warn/10");
  expect(view.getByRole("button", { name: t("th.image_preview") }).className).toContain(
    "grayscale",
  );
  expect(view.getByTitle(t("cb.model_no_images"))).toBeTruthy();
  act(() => useComposer.getState().setText(SESSION_ID, withText ? "查看 #1" : "#1"));
  fireEvent.click(view.getByRole("button", { name: t("cb.send") }));
  if (withText) {
    expect(send).toHaveBeenCalledWith(SESSION_ID, [{ type: "text", text: "查看" }], {});
  } else {
    expect(send).not.toHaveBeenCalled();
  }
  expect(warning).toHaveBeenCalledWith(t("cb.images_retained"));
  expect(useComposer.getState().drafts[SESSION_ID].images).toEqual([image]);
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("#1");

  act(() => setImageSupport(true));
  await waitFor(() => expect(view.queryByRole("alert")).toBeNull());
  expect(view.getByRole("button", { name: t("th.image_preview") }).className).not.toContain(
    "grayscale",
  );
  fireEvent.click(view.getByRole("button", { name: t("cb.send") }));
  expect(send).toHaveBeenLastCalledWith(
    SESSION_ID,
    [
      { type: "text", text: "#1" },
      { type: "image", number: 1, source: image.source },
    ],
    {},
  );
  expect(useComposer.getState().drafts[SESSION_ID].images).toEqual([]);
});

it("从 Ask 附件绘图可原位替换，再次打开保留矢量稿和当前题的附件编号", async () => {
  const request = multiAsk();
  useTranscript.setState({ asks: { [SESSION_ID]: [request] } });
  const key = askDraftKey(request.request_id, request.questions[0].id);
  const image = { id: "map", name: "map.png", source: { Url: "data:image/png;base64,AA==" } };
  useComposer.getState().restore(key, { text: "#1", images: [image], files: [] });
  useComposer.getState().setText(SESSION_ID, "会话草稿");
  const view = render(<ComposerBar sessionId={SESSION_ID} />, { wrapper: TooltipProvider });
  try {
    fireEvent.click(view.getByRole("button", { name: t("ic.comment") }));
    expect(view.getByRole("button", { name: t("ic.comment") }).getAttribute("aria-pressed")).toBe(
      "true",
    );
    fireEvent.click(view.getByRole("button", { name: t("sk.annotate") }));
    expect(view.queryByRole("dialog")).toBeNull();
    const sketch = useSketchModal.getState().request;
    expect(sketch).toMatchObject({
      backgroundImage: { src: image.source.Url },
      allowReplace: true,
    });
    const document = createEmptyDocument();
    await act(async () => {
      await sketch?.onConfirm({
        mode: "replace",
        document,
        file: new File(["new"], image.name, { type: "image/png" }),
        dataUrl: "data:image/png;base64,bmV3",
        base64: "bmV3",
        mediaType: "image/png",
      });
      useSketchModal.getState().close();
    });
    expect(useComposer.getState().drafts[key]).toMatchObject({
      text: "#1",
      images: [{ id: image.id, sketch: document, source: { Base64: { data: "bmV3" } } }],
    });
    expect(useComposer.getState().drafts[SESSION_ID].text).toBe("会话草稿");
    fireEvent.click(view.getByRole("button", { name: t("sk.edit_sketch") }));
    expect(useSketchModal.getState().request?.initialDocument).toBe(document);
  } finally {
    useSketchModal.getState().close();
  }
});

it("Ask 回车不提交纯图片回答，有文字时提交回答并将图片留在普通输入框", async () => {
  const resolve = vi.spyOn(transcript, "resolveAsk");
  const warning = vi.spyOn(toast, "warning").mockReturnValue("warning");
  const request = multiAsk();
  request.questions = request.questions.slice(0, 1);
  useConnection.setState({
    config: {
      cwd: "/tmp/demo",
      agents: [],
      default_model: "gpt-test",
      models: [{ id: "gpt-test", display_name: "纯文本模型", inputs: ["text"] }],
    },
  });
  useTranscript.setState({ asks: { [SESSION_ID]: [request] } });
  const key = askDraftKey(request.request_id, request.questions[0].id);
  const image = {
    id: "ask-image",
    name: "shot.png",
    source: { Url: "https://example.invalid/shot.png" },
  };
  useComposer.getState().restore(key, { text: "#1", images: [image], files: [] });
  useComposer.getState().setText(SESSION_ID, "原有草稿");
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );
  const editor = view.container.querySelector(".cm-content") as HTMLElement;
  fireEvent.keyDown(editor, { key: "Enter", code: "Enter" });
  expect(resolve).not.toHaveBeenCalled();
  expect(warning).toHaveBeenCalledWith(t("cb.images_retained"));
  expect(useComposer.getState().drafts[key].images).toEqual([image]);
  act(() => useComposer.getState().setText(key, "补充文字 #1"));
  await act(async () => {
    fireEvent.keyDown(editor, { key: "Enter", code: "Enter" });
  });
  expect(resolve).toHaveBeenCalledWith(SESSION_ID, request.request_id, {
    answers: [{ id: request.questions[0].id, selected: [], custom: "补充文字" }],
  });
  expect(useComposer.getState().drafts[key]).toBeUndefined();
  expect(useComposer.getState().drafts[SESSION_ID].text).toBe("原有草稿");
  expect(useComposer.getState().drafts[SESSION_ID].images).toMatchObject([
    { source: image.source },
  ]);
});

it("Ask 预览同格叠放稳住高度且不重挂，键盘与指针高亮互斥同步", () => {
  const request = multiAsk();
  useTranscript.setState({ asks: { [SESSION_ID]: [request] } });
  const view = render(
    <TooltipProvider>
      <ComposerBar sessionId={SESSION_ID} />
    </TooltipProvider>,
  );

  const stack = view.container.querySelector('[data-slot="ask-preview-stack"]') as HTMLElement;
  expect(stack).toBeTruthy();
  const cards = Array.from(stack.children) as HTMLElement[];
  expect(cards).toHaveLength(2);
  expect(cards.every((card) => card.className.includes("col-start-1 row-start-1"))).toBe(true);
  expect(cards[0].getAttribute("data-slot")).toBe("ask-preview");
  expect(cards[0].getAttribute("aria-hidden")).toBeNull();
  expect(cards[0].hasAttribute("inert")).toBe(false);
  expect(cards[1].getAttribute("data-slot")).toBeNull();
  expect(cards[1].getAttribute("aria-hidden")).toBe("true");
  expect(cards[1].hasAttribute("inert")).toBe(true);

  const firstOption = view.getByRole("button", { name: /按任务自动录制/ });
  const secondOption = view.getByRole("button", { name: /每次脚本独立视频/ });
  // 悬停高亮只由受控状态驱动，避免与 CSS :hover 叠出双高亮。
  expect(firstOption.className).not.toContain("hover:bg-surface-hover");
  expect(secondOption.className).not.toContain("hover:bg-surface-hover");

  fireEvent.keyDown(window, { key: "ArrowDown" });
  expect(Array.from(stack.children)).toEqual(cards);
  expect(cards[0].getAttribute("data-slot")).toBeNull();
  expect(cards[0].getAttribute("aria-hidden")).toBe("true");
  expect(cards[0].hasAttribute("inert")).toBe(true);
  expect(cards[1].getAttribute("data-slot")).toBe("ask-preview");
  expect(cards[1].getAttribute("aria-hidden")).toBeNull();
  expect(cards[1].hasAttribute("inert")).toBe(false);

  // 键盘切走后，在原选项内移动指针立即同步回该选项，不要求先移出再移入。
  fireEvent.mouseMove(firstOption);
  expect(cards[0].getAttribute("data-slot")).toBe("ask-preview");
  expect(cards[1].getAttribute("data-slot")).toBeNull();
});
