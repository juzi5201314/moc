import { undo } from "@codemirror/commands";
import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { toast } from "sonner";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { useComposer } from "@/store/composer";
import { ComposerBar } from "./composer-bar";

class Recognition {
  static latest: Recognition;
  lang = "";
  continuous = false;
  interimResults = false;
  start = vi.fn(() => {
    Recognition.latest = this;
    this.onstart?.();
  });
  stop = vi.fn();
  abort = vi.fn();
  onstart?: () => void;
  onspeechstart?: () => void;
  onspeechend?: () => void;
  onresult?: (event: { results: unknown[]; resultIndex: number }) => void;
  onerror?: (event: { error: string }) => void;
  onend?: () => void;
}

const draft = "draft-session";
function composer(sessionId = draft) {
  return (
    <TooltipProvider>
      <ComposerBar sessionId={sessionId} inline />
    </TooltipProvider>
  );
}

beforeEach(() => {
  useI18n.setState({ locale: "zh" });
  vi.stubGlobal("isSecureContext", true);
  vi.stubGlobal("SpeechRecognition", Recognition);
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Object.defineProperties(Range.prototype, {
    getClientRects: { configurable: true, value: () => [] },
    getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  useComposer.setState({ drafts: {}, pending: {} });
});

it("非安全上下文或缺少识别 API 时不占用工具栏，支持 WebKit 前缀", () => {
  vi.stubGlobal("isSecureContext", false);
  const view = render(composer());
  expect(view.queryByLabelText("Dictate")).toBeNull();
  vi.stubGlobal("isSecureContext", true);
  vi.stubGlobal("SpeechRecognition", undefined);
  view.rerender(composer());
  expect(view.queryByLabelText("Dictate")).toBeNull();
  vi.stubGlobal("webkitSpeechRecognition", Recognition);
  view.rerender(composer());
  fireEvent.click(view.getByLabelText("Dictate"));
  expect(Recognition.latest).toMatchObject({
    lang: "zh-CN",
    continuous: true,
    interimResults: true,
  });
  view.unmount();
  expect(Recognition.latest.abort).toHaveBeenCalledOnce();
});

it("中间结果只预览；按光标插入定稿，停止时接收末句且可撤销", async () => {
  useComposer.getState().setText(draft, "前后");
  const view = render(composer());
  const editor = await waitFor(() => {
    const found = EditorView.findFromDOM(view.getByRole("textbox"));
    if (!found) throw new Error("编辑器未挂载");
    return found;
  });
  act(() => editor.dispatch({ selection: { anchor: 1 } }));
  fireEvent.click(view.getByLabelText("Dictate"));
  const mic = Recognition.latest;
  const first = { 0: { transcript: "一句" }, isFinal: true };
  const interim = { 0: { transcript: "临时" }, isFinal: false };
  act(() => mic.onresult?.({ results: [first, interim], resultIndex: 0 }));
  expect(editor.contentDOM.textContent).toBe("前一句临时后");
  expect(useComposer.getState().drafts[draft].text).toBe("前一句后");
  act(() => editor.dispatch({ selection: { anchor: 1 } }));
  expect(editor.contentDOM.textContent).toBe("前临时一句后");
  act(() => editor.dispatch({ selection: { anchor: 3 } }));
  fireEvent.click(view.getByLabelText("Stop dictation"));
  expect(mic.stop).toHaveBeenCalledOnce();
  act(() => {
    mic.onresult?.({
      results: [first, { 0: { transcript: "两句" }, isFinal: true }],
      resultIndex: 1,
    });
    mic.onend?.();
  });
  expect(useComposer.getState().drafts[draft].text).toBe("前一句两句后");
  expect(editor.state.selection.main.head).toBe(5);
  act(() => {
    undo(editor);
  });
  expect(useComposer.getState().drafts[draft].text).toBe("前一句后");
});

it("连续修订预览，短暂停顿后继续说话，停顿结束时只写入最后的定稿", () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const view = render(composer());
  const box = view.getByRole("textbox");
  const editor = EditorView.findFromDOM(box);
  if (!editor) throw new Error("编辑器未挂载");
  fireEvent.click(view.getByLabelText("Dictate"));
  const mic = Recognition.latest;
  const preview = (transcript: string) => ({ 0: { transcript }, isFinal: false });
  act(() => {
    mic.onspeechstart?.();
    mic.onresult?.({ results: [preview("你好")], resultIndex: 0 });
    mic.onspeechend?.();
  });
  expect(box.textContent).toBe("你好");
  expect(editor.state.doc.length).toBe(0);
  act(() => {
    vi.advanceTimersByTime(1500);
    mic.onspeechstart?.();
    vi.advanceTimersByTime(1000);
  });
  expect(mic.stop).not.toHaveBeenCalled();
  act(() => {
    mic.onresult?.({ results: [preview("您好"), preview("世界")], resultIndex: 0 });
    vi.advanceTimersByTime(1500);
    mic.onresult?.({ results: [preview("您好世界！")], resultIndex: 0 });
    vi.advanceTimersByTime(1000);
  });
  expect(box.textContent).toBe("您好世界！");
  expect(useComposer.getState().drafts[draft]?.text).toBeFalsy();
  expect(mic.stop).not.toHaveBeenCalled();
  act(() => {
    vi.advanceTimersByTime(1000);
  });
  expect(mic.stop).toHaveBeenCalledOnce();
  expect(view.getByText("正在确认最后一句…")).toBeTruthy();
  act(() => {
    mic.onresult?.({
      results: [{ 0: { transcript: "你好，世界！" }, isFinal: true }],
      resultIndex: 0,
    });
    mic.onspeechend?.();
    mic.onend?.();
    vi.advanceTimersByTime(3000);
  });
  expect(mic.stop).toHaveBeenCalledOnce();
  expect(box.textContent).toBe("你好，世界！");
  expect(useComposer.getState().drafts[draft].text).toBe("你好，世界！");
  expect(view.getByLabelText("Dictate")).toBeTruthy();
});

it("取消听写保留定稿，旧的停顿计时不会停止下一次听写", () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const view = render(composer());
  fireEvent.click(view.getByLabelText("Dictate"));
  const mic = Recognition.latest;
  act(() => {
    mic.onresult?.({
      results: [
        { 0: { transcript: "保留" }, isFinal: true },
        { 0: { transcript: "预览" }, isFinal: false },
      ],
      resultIndex: 0,
    });
    mic.onspeechend?.();
  });
  fireEvent.click(view.getByLabelText("Cancel dictation"));
  expect(mic.abort).toHaveBeenCalledOnce();
  expect(view.getByRole("textbox").textContent).toBe("保留");
  fireEvent.click(view.getByLabelText("Dictate"));
  act(() => {
    vi.advanceTimersByTime(3000);
  });
  expect(mic.stop).not.toHaveBeenCalled();
  expect(Recognition.latest.stop).not.toHaveBeenCalled();
  act(() => {
    Recognition.latest.onspeechstart?.();
    Recognition.latest.onspeechend?.();
    vi.advanceTimersByTime(2000);
  });
  expect(Recognition.latest.stop).toHaveBeenCalledOnce();
});

it("拒绝权限后可重试，切换草稿时中止听写并丢弃迟到的结果", async () => {
  const error = vi.spyOn(toast, "error").mockReturnValue(1);
  const view = render(composer());
  await waitFor(() => {
    expect(EditorView.findFromDOM(view.getByRole("textbox"))).not.toBeNull();
  });
  fireEvent.click(view.getByLabelText("Dictate"));
  act(() => Recognition.latest.onerror?.({ error: "not-allowed" }));
  expect(error).toHaveBeenCalledOnce();
  fireEvent.click(view.getByLabelText("Dictate"));
  const mic = Recognition.latest;
  const late = mic.onresult;
  act(() => late?.({ results: [{ 0: { transcript: "临时" }, isFinal: false }], resultIndex: 0 }));
  expect(view.getByRole("textbox").textContent).toContain("临时");
  expect(useComposer.getState().drafts[draft]?.text).toBeFalsy();
  await act(async () => view.rerender(composer("b")));
  expect(view.getByRole("textbox").textContent).not.toContain("临时");
  expect(mic.abort).toHaveBeenCalledOnce();
  act(() => late?.({ results: [{ 0: { transcript: "迟到" }, isFinal: true }], resultIndex: 0 }));
  expect(view.getByLabelText("Dictate")).toBeTruthy();
  expect(useComposer.getState().drafts.b?.text).toBeFalsy();
});
