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
