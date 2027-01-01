import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  AlertDialog,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogTitle,
} from "./alert-dialog";
import { Dialog, DialogContent, DialogDescription, DialogTitle, DialogTrigger } from "./dialog";

afterEach(() => {
  cleanup();
  delete document.documentElement.dataset.modalBackdrop;
});

describe("Dialog / AlertDialog 性能与模态契约", () => {
  it("打开 Dialog 时不注册 non-passive wheel/touchmove 监听，且遮罩与内容不触发意外 transition", () => {
    const addListener = vi.spyOn(document, "addEventListener");
    try {
      render(
        <Dialog open>
          <DialogContent>
            <DialogTitle>Settings</DialogTitle>
            <DialogDescription>Config</DialogDescription>
          </DialogContent>
        </Dialog>,
      );

      const nonPassiveScroll = addListener.mock.calls.filter(([type, , options]) => {
        if (type !== "wheel" && type !== "touchmove") return false;
        return typeof options === "object" && options !== null && options.passive === false;
      });
      expect(nonPassiveScroll).toEqual([]);

      const overlay = document.querySelector('[data-slot="dialog-overlay"]');
      const content = document.querySelector('[data-slot="dialog-content"]');
      expect(overlay?.getAttribute("data-state")).toBe("open");
      expect(overlay?.className).not.toContain("backdrop-blur");
      expect(overlay?.className).toContain("animation-duration-200");
      expect(overlay?.className).not.toMatch(/(?<!animation-)duration-200/);
      expect(content?.className).toContain("animation-duration-200");
      expect(content?.className).not.toMatch(/(?<!animation-)duration-200/);
      expect(content?.className).not.toContain("translate-x-[-50%]");
      expect(document.documentElement.dataset.modalBackdrop).toBe("true");
    } finally {
      addListener.mockRestore();
    }
  });

  it("非受控打开、点击遮罩关闭 Dialog，且 AlertDialog 点击遮罩不关闭并正确维护嵌套底景模糊计数", async () => {
    const onAlertChange = vi.fn();
    const { rerender } = render(
      <>
        <Dialog>
          <DialogTrigger>Open</DialogTrigger>
          <DialogContent>
            <DialogTitle>Outer</DialogTitle>
            <DialogDescription>Outer desc</DialogDescription>
          </DialogContent>
        </Dialog>
        <AlertDialog open={false} onOpenChange={onAlertChange}>
          <AlertDialogContent>
            <AlertDialogTitle>Confirm</AlertDialogTitle>
            <AlertDialogDescription>Sure?</AlertDialogDescription>
          </AlertDialogContent>
        </AlertDialog>
      </>,
    );

    expect(document.documentElement.dataset.modalBackdrop).toBeUndefined();
    fireEvent.click(screen.getByRole("button", { name: "Open" }));
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(document.documentElement.dataset.modalBackdrop).toBe("true");

    // 嵌套打开 AlertDialog 后再关闭 AlertDialog，底景模糊仍由外层 Dialog 维持。
    rerender(
      <>
        <Dialog>
          <DialogTrigger>Open</DialogTrigger>
          <DialogContent>
            <DialogTitle>Outer</DialogTitle>
            <DialogDescription>Outer desc</DialogDescription>
          </DialogContent>
        </Dialog>
        <AlertDialog open onOpenChange={onAlertChange}>
          <AlertDialogContent>
            <AlertDialogTitle>Confirm</AlertDialogTitle>
            <AlertDialogDescription>Sure?</AlertDialogDescription>
          </AlertDialogContent>
        </AlertDialog>
      </>,
    );

    const alertOverlay = document.querySelector('[data-slot="alert-dialog-overlay"]') as HTMLElement;
    await new Promise((resolve) => window.setTimeout(resolve, 0));
    fireEvent.pointerDown(alertOverlay, { button: 0 });
    fireEvent.click(alertOverlay);
    expect(onAlertChange).not.toHaveBeenCalled();
    expect(document.documentElement.dataset.modalBackdrop).toBe("true");

    rerender(
      <>
        <Dialog>
          <DialogTrigger>Open</DialogTrigger>
          <DialogContent>
            <DialogTitle>Outer</DialogTitle>
            <DialogDescription>Outer desc</DialogDescription>
          </DialogContent>
        </Dialog>
        <AlertDialog open={false} onOpenChange={onAlertChange}>
          <AlertDialogContent>
            <AlertDialogTitle>Confirm</AlertDialogTitle>
            <AlertDialogDescription>Sure?</AlertDialogDescription>
          </AlertDialogContent>
        </AlertDialog>
      </>,
    );
    expect(document.documentElement.dataset.modalBackdrop).toBe("true");

    // 点击外层 Dialog 遮罩后正常关闭并清除底景模糊。
    await new Promise((resolve) => window.setTimeout(resolve, 0));
    const dialogOverlay = document.querySelector('[data-slot="dialog-overlay"]') as HTMLElement;
    fireEvent.pointerDown(dialogOverlay, { button: 0 });
    fireEvent.click(dialogOverlay);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.documentElement.dataset.modalBackdrop).toBeUndefined();
  });
});
