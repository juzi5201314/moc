import { fireEvent, render } from "@testing-library/react";
import { createRef } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { BrowserCanvas } from "./browser-canvas";

afterEach(() => vi.unstubAllGlobals());

it("原生输入法只提交完成文本，过滤合成按键并保留剪贴板操作", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  const send = vi.fn(() => true);
  const view = render(
    <BrowserCanvas
      canvasRef={createRef<HTMLCanvasElement>()}
      connected
      hasFrame
      interactive
      active
      width={1280}
      height={800}
      viewportMode="desktop"
      hint={null}
      send={send}
    />,
  );
  const input = view.getByRole("textbox");
  fireEvent.compositionStart(input);
  fireEvent.keyDown(input, { key: "Process", keyCode: 229 });
  fireEvent.input(input, { target: { value: "你好" }, isComposing: true });
  expect(send).not.toHaveBeenCalled();
  fireEvent.compositionEnd(input, { data: "你好" });
  fireEvent.input(input, { target: { value: "你好" }, inputType: "insertFromComposition" });
  expect(send).toHaveBeenCalledTimes(1);
  expect(send).toHaveBeenLastCalledWith({ type: "insert_text", text: "你好" });
  fireEvent.keyDown(input, { key: "c", code: "KeyC", ctrlKey: true });
  expect(send).toHaveBeenLastCalledWith({ type: "copy", cut: false });
  fireEvent.paste(input, { clipboardData: { getData: () => "粘贴文本" } });
  expect(send).toHaveBeenLastCalledWith({ type: "insert_text", text: "粘贴文本" });
  view.unmount();
});

it("拖拽移动正确推导按住按键，并支持 CSS 光标同步与 AI 伴随光标渲染", () => {
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  // 同步执行 rAF 以确定性验证合帧发送
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    cb(0);
    return 1;
  });
  vi.stubGlobal("cancelAnimationFrame", () => {});

  const send = vi.fn(() => true);
  const canvasRef = createRef<HTMLCanvasElement>();
  const view = render(
    <BrowserCanvas
      canvasRef={canvasRef}
      connected
      hasFrame
      interactive
      active
      width={1280}
      height={800}
      viewportMode="desktop"
      hint={null}
      cssCursor="text"
      send={send}
    />,
  );
  const canvas = view.getByLabelText("Browser view");
  expect(canvas.style.cursor).toBe("text");
  canvas.getBoundingClientRect = () =>
    ({
      left: 0,
      top: 0,
      width: 640,
      height: 400,
      right: 640,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON() {},
    }) as DOMRect;

  fireEvent.pointerMove(canvas, { clientX: 320, clientY: 200, buttons: 1 });
  expect(send).toHaveBeenLastCalledWith(
    expect.objectContaining({ type: "mouse", kind: "move", button: "left", buttons: 1 }),
  );
  fireEvent.pointerDown(canvas, { clientX: 100, clientY: 100, button: 3, buttons: 8 });
  expect(send).toHaveBeenLastCalledWith(
    expect.objectContaining({ type: "mouse", kind: "down", button: "back" }),
  );

  // 切换到非交互 AI 运行态时渲染意图胶囊与底部接管/停止控制按钮
  view.rerender(
    <BrowserCanvas
      canvasRef={canvasRef}
      connected
      hasFrame
      interactive={false}
      active
      agentBusy
      cursorState="clicking"
      clickSeq={2}
      width={1280}
      height={800}
      viewportMode="desktop"
      hint={{
        session_id: "s1",
        action: "click",
        label: "Clicking Sign in",
        x: 100,
        y: 80,
        width: 120,
        height: 40,
        cursor_state: "clicking",
        timestamp_ms: 1000,
        click_seq: 2,
        page_theme: "dark",
      }}
      send={send}
    />,
  );
  expect(view.getByText("Clicking Sign in")).toBeTruthy();
  expect(view.getByRole("button", { name: "Take over" })).toBeTruthy();
  expect(view.getByRole("button", { name: "Stop" })).toBeTruthy();
  view.unmount();
});
