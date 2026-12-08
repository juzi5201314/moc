// @vitest-environment jsdom
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useBrowser } from "@/store/browser";
import { useBrowserStream } from "./use-browser-stream";

vi.mock("@/lib/web-api", () => ({ browserWsUrl: (id: string) => `ws://localhost/browser/${id}` }));

class TestSocket {
  static OPEN = 1;
  static instances: TestSocket[] = [];
  readyState = 1;
  binaryType = "";
  onopen: (() => void) | null = null;
  onclose: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((event: { data: unknown }) => void) | null = null;
  send = vi.fn();
  close() {
    this.readyState = 3;
    this.onclose?.();
  }
  constructor() {
    TestSocket.instances.push(this);
  }
  state(target: string, width: number) {
    this.onmessage?.({
      data: JSON.stringify({
        type: "state",
        state: {
          session_id: "test",
          active: true,
          tabs: [{ id: target, active: true, title: target, url: "about:blank" }],
          viewport_width: width,
          viewport_height: 800,
          control_mode: "agent",
          agent_busy: false,
        },
      }),
    });
  }
  frame(id: number) {
    const bytes = new ArrayBuffer(9);
    new DataView(bytes).setBigUint64(0, BigInt(id), false);
    this.onmessage?.({ data: bytes });
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
  useBrowser.setState({ bySession: {} });
  TestSocket.instances = [];
});

it("视口更新保留连接，切页签后丢弃仍在解码的旧帧并确认背压", async () => {
  vi.stubGlobal("WebSocket", TestSocket);
  let complete: (bitmap: ImageBitmap) => void = () => {};
  vi.stubGlobal(
    "createImageBitmap",
    vi.fn(
      () =>
        new Promise<ImageBitmap>((resolve) => {
          complete = resolve;
        }),
    ),
  );
  const draw = vi.fn();
  const { result, unmount } = renderHook(() => useBrowserStream("test"));
  const canvas = document.createElement("canvas");
  canvas.getContext = vi.fn(() => ({ drawImage: draw })) as unknown as typeof canvas.getContext;
  result.current.canvasRef.current = canvas;
  const socket = TestSocket.instances[0];
  act(() => {
    socket.onopen?.();
    socket.state("one", 1280);
    socket.frame(1);
  });
  act(() => {
    socket.state("one", 800);
  });
  expect(TestSocket.instances).toHaveLength(1);
  const oldFrame = { width: 1280, height: 800, close: vi.fn() } as unknown as ImageBitmap;
  act(() => {
    socket.state("two", 800);
    complete(oldFrame);
  });
  await waitFor(() => expect(oldFrame.close).toHaveBeenCalledOnce());
  expect(draw).not.toHaveBeenCalled();
  expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: "ack", frame_id: 1 }));
  act(() => {
    socket.frame(2);
  });
  const newFrame = { width: 800, height: 800, close: vi.fn() } as unknown as ImageBitmap;
  act(() => {
    complete(newFrame);
  });
  await waitFor(() => expect(result.current.hasFrame).toBe(true));
  expect(draw).toHaveBeenCalledWith(newFrame, 0, 0);
  expect(canvas.width).toBe(800);
  unmount();
  expect(socket.readyState).toBe(3);
});
