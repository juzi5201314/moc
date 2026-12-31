import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { createRef, type RefObject, useImperativeHandle, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ComposerEditorHandle, ComposerEditorProps } from "./composer-editor";
import { LazyComposerEditor } from "./composer-editor-lazy";
import { editorMaxHeight } from "./composer-layout";

const fakeEditorCallbacks = {
  focus: vi.fn(),
  setCaret: vi.fn(),
  dictate: vi.fn(),
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  fakeEditorCallbacks.focus = vi.fn();
  fakeEditorCallbacks.setCaret = vi.fn();
  fakeEditorCallbacks.dictate = vi.fn();
});

function FakeCodeMirrorEditor({ value, ref }: ComposerEditorProps) {
  useImperativeHandle(
    ref,
    () => ({
      focus: fakeEditorCallbacks.focus,
      setCaret: fakeEditorCallbacks.setCaret,
      dictate: fakeEditorCallbacks.dictate,
      element: () => null,
      commandChipElement: () => null,
    }),
    [],
  );
  return <div data-testid="real-cm-editor">{value}</div>;
}

function ControlledHarness({
  draftKey = "d1",
  loader,
  onKeyDown,
  editorRef,
}: {
  draftKey?: string;
  loader: () => Promise<{ default: (props: ComposerEditorProps) => React.JSX.Element }>;
  onKeyDown: ComposerEditorProps["onKeyDown"];
  editorRef?: RefObject<ComposerEditorHandle | null>;
}) {
  const [value, setValue] = useState("");
  return (
    <LazyComposerEditor
      key={draftKey}
      ref={editorRef}
      editorLoader={loader}
      value={value}
      chips={[]}
      placeholder="Ask anything (`Ctrl+Enter` to queue)"
      minHeight={64}
      maxHeight={320}
      attributes={{ "aria-label": "Message input", "aria-autocomplete": "list" }}
      onChange={(next) => setValue(next)}
      onCursor={() => {}}
      onKeyDown={onKeyDown}
      onPaste={() => false}
      onCopy={() => false}
    />
  );
}

function DraftSwitcher({ draftKey }: { draftKey: string }) {
  return (
    <LazyComposerEditor
      key={draftKey}
      value=""
      chips={[]}
      placeholder="Ask"
      minHeight={64}
      maxHeight={320}
      attributes={{ "aria-label": "Message input" }}
      onChange={() => {}}
      onCursor={() => {}}
      onKeyDown={() => false}
      onPaste={() => false}
      onCopy={() => false}
    />
  );
}

describe("LazyComposerEditor 懒加载与无损交接", () => {
  it("加载期间渲染等高轻量 textarea，承接输入/快捷键，加载完成后无损交接文本、焦点与光标位置", async () => {
    const deferred = Promise.withResolvers<{
      default: (props: ComposerEditorProps) => React.JSX.Element;
    }>();
    const onKeyDownSpy = vi.fn(() => false);
    const editorRef = createRef<ComposerEditorHandle>();

    const view = render(
      <ControlledHarness
        loader={() => deferred.promise}
        onKeyDown={onKeyDownSpy}
        editorRef={editorRef}
      />,
    );

    // 1. 加载期间渲染等高 textarea，保留 aria 属性与去反引号占位文案
    const textarea = view.getByRole("textbox", { name: "Message input" }) as HTMLTextAreaElement;
    expect(textarea.tagName).toBe("TEXTAREA");
    expect(textarea.style.minHeight).toBe("64px");
    expect(textarea.style.maxHeight).toBe(editorMaxHeight(320));
    expect(textarea.placeholder).toBe("Ask anything (Ctrl+Enter to queue)");

    // 2. 用户在加载完成前聚焦、键入文本并调整光标位置，按 Enter 可触发提交回调
    fireEvent.focus(textarea);
    fireEvent.change(textarea, { target: { value: "hello world", selectionStart: 5 } });
    textarea.setSelectionRange(5, 5);
    fireEvent.select(textarea);
    fireEvent.keyDown(textarea, { key: "Enter" });
    expect(onKeyDownSpy).toHaveBeenCalledTimes(1);

    // 3. chunk 解析完成后无损交接文本与光标位置
    await act(async () => {
      deferred.resolve({ default: FakeCodeMirrorEditor });
      await deferred.promise;
    });

    const real = await view.findByTestId("real-cm-editor");
    expect(real.textContent).toBe("hello world");
    expect(fakeEditorCallbacks.setCaret).toHaveBeenCalledWith(5);
  });

  it("IME 组字期间暂缓切换到 CodeMirror，compositionend 后再完成交接", async () => {
    const deferred = Promise.withResolvers<{
      default: (props: ComposerEditorProps) => React.JSX.Element;
    }>();
    const onKeyDownSpy = vi.fn(() => false);

    const view = render(
      <ControlledHarness loader={() => deferred.promise} onKeyDown={onKeyDownSpy} />,
    );
    const textarea = view.getByRole("textbox", { name: "Message input" }) as HTMLTextAreaElement;

    fireEvent.focus(textarea);
    fireEvent.compositionStart(textarea);
    fireEvent.change(textarea, { target: { value: "ni", selectionStart: 2 } });

    // 组字期间即使 chunk 就绪，也保持 textarea 不中断 IME
    await act(async () => {
      deferred.resolve({ default: FakeCodeMirrorEditor });
      await deferred.promise;
    });
    expect(view.queryByTestId("real-cm-editor")).toBeNull();
    expect(view.getByRole("textbox", { name: "Message input" }).tagName).toBe("TEXTAREA");

    // 组字结束后立即切换到真实编辑器并保留已提交文本
    fireEvent.change(textarea, { target: { value: "你好", selectionStart: 2 } });
    fireEvent.compositionEnd(textarea);

    const real = await view.findByTestId("real-cm-editor");
    expect(real.textContent).toBe("你好");
  });

  it("默认懒加载完成后切换草稿 key 不再闪回 textarea 回退态", async () => {
    Object.defineProperties(Range.prototype, {
      getClientRects: { configurable: true, value: () => [] },
      getBoundingClientRect: { configurable: true, value: () => new DOMRect() },
    });

    const view = render(<DraftSwitcher draftKey="draft-a" />);
    await waitFor(() => expect(view.container.querySelector(".cm-content")).not.toBeNull(), {
      timeout: 5000,
    });

    // 切换 draftKey 重建实例时应直接同步挂载 CodeMirror，不闪回 textarea
    view.rerender(<DraftSwitcher draftKey="draft-b" />);
    expect(view.container.querySelector("textarea")).toBeNull();
    expect(view.container.querySelector(".cm-content")).not.toBeNull();
  });
});
