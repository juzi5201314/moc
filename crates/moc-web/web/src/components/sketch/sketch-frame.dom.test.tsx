import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createPortal } from "react-dom";
import { afterEach, expect, it, vi } from "vitest";
import { SketchFrame } from "./sketch-frame";

afterEach(cleanup);

it("画板锁住工作台但允许原生子弹窗接收焦点，放弃修改需要确认", () => {
  const close = vi.fn();
  const root = document.createElement("div");
  root.id = "root";
  document.body.append(root);
  const { unmount } = render(
    <SketchFrame
      open
      canSubmit
      dirty
      busy={false}
      saveAndAttach={false}
      onConfirm={vi.fn()}
      onModeChange={vi.fn()}
      onAspectChange={vi.fn()}
      onClose={close}
    >
      {createPortal(<input aria-label="Export filename" />, document.body)}
    </SketchFrame>,
    { container: root },
  );

  expect(root.inert).toBe(true);
  expect(document.body.style.pointerEvents).not.toBe("none");
  const input = screen.getByRole("textbox");
  act(() => input.focus());
  expect(document.activeElement).toBe(input);
  fireEvent.keyDown(input, { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(close).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Discard" }));
  expect(close).toHaveBeenCalledOnce();
  unmount();
  expect(root.inert).not.toBe(true);
});
