import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useComposer } from "@/store/composer";
import {
  attachLocal,
  disconnect,
  listTabs,
  personal,
  shareDisplay,
  stopDisplay,
} from "@/store/personal-browser";
import { AddContextMenu } from "./add-context-menu";

vi.mock("@/protocol/client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/protocol/client")>()),
  wsUrl: (url: string) => url,
}));
afterEach(() => {
  cleanup();
  window.dispatchEvent(new Event("pagehide"));
  vi.unstubAllGlobals();
});
it("窄屏加号原地钻取，不连接 CDP，系统选择器直接响应点击", async () => {
  vi.stubGlobal("innerWidth", 380);
  vi.stubGlobal("isSecureContext", true);
  const track = new EventTarget() as EventTarget & { stop: ReturnType<typeof vi.fn> };
  track.stop = vi.fn();
  const getDisplayMedia = vi
    .fn()
    .mockResolvedValue({ getTracks: () => [track], getVideoTracks: () => [track] });
  Object.defineProperty(navigator, "mediaDevices", {
    value: { getDisplayMedia },
    configurable: true,
  });
  const view = render(
    <TooltipProvider>
      <AddContextMenu
        disabled={false}
        canCommand
        canSkill
        onDrawSketch={vi.fn()}
        onUpload={vi.fn()}
        onBrowseServer={vi.fn()}
        onInsert={vi.fn()}
        onInsertRef={vi.fn()}
        onClose={vi.fn()}
      />
    </TooltipProvider>,
  );
  fireEvent.keyDown(view.getByRole("button"), { key: "Enter" });
  const browser = await view.findByText("Browser");
  expect(view.queryByText("Use tab…")).toBeNull();
  fireEvent.click(browser);
  expect(view.getByText("Open browser")).toBeTruthy();
  expect(view.getByText("Use tab…")).toBeTruthy();
  fireEvent.click(view.getByText("Share screen…"));
  expect(getDisplayMedia).toHaveBeenCalledWith({ video: true, audio: false });
  await waitFor(() => expect(personal("draft-session").stream).toBeTruthy());
  track.dispatchEvent(new Event("ended"));
  expect(track.stop).toHaveBeenCalledOnce();
  expect(personal("draft-session").stream).toBeUndefined();
});
it("停用后迟到流立即释放，不转给另一个对话", async () => {
  const stop = vi.fn();
  vi.stubGlobal("isSecureContext", true);
  Object.defineProperty(navigator, "mediaDevices", {
    value: {
      getDisplayMedia: async () => ({ getTracks: () => [{ stop }], getVideoTracks: () => [{}] }),
    },
    configurable: true,
  });
  const result = shareDisplay("a");
  stopDisplay("a");
  await result;
  expect(stop).toHaveBeenCalledOnce();
  expect(personal("a").stream).toBeUndefined();
});
it("同一拾取轮次只消费一次，草稿与普通存储不含附件，断线后拒收旧结果", () => {
  const draft = useComposer.getState().drafts;
  class FakeSocket {
    static OPEN = 1;
    static current: FakeSocket;
    send = vi.fn();
    close = vi.fn();
    readyState = 1;
    onmessage = (_e: { data: string }) => {};
    constructor() {
      FakeSocket.current = this;
    }
  }
  vi.stubGlobal("WebSocket", FakeSocket);
  listTabs("a");
  const receive = (type: string) =>
    FakeSocket.current.onmessage({
      data: JSON.stringify({
        type,
        round: "r",
        items: [
          { name: "private-one", ref: "p1" },
          { name: "private-two", ref: "p2" },
        ],
      }),
    });
  receive("picking");
  receive("picked");
  receive("picked");
  expect(personal("a").items.map((i) => i.name)).toEqual(["private-one", "private-two"]);
  attachLocal("a", [{ image: "local-pixels" }]);
  expect(personal("b").items).toEqual([]);
  expect(useComposer.getState().drafts).toBe(draft);
  expect(JSON.stringify(localStorage)).not.toContain("private-one");
  disconnect("a");
  receive("picking");
  receive("picked");
  expect(personal("a").items).toHaveLength(1);
  window.dispatchEvent(new Event("pagehide"));
  expect(personal("a").items).toEqual([]);
});
