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
  bufferedAmount = 0;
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
  /** 16 字节大端帧头 `[frame_id:u64][w:u16][h:u16][gen:u16][flags:u16][jpeg]` */
  frame(id: number, generation = 1, width = 1280, height = 800) {
    const bytes = new ArrayBuffer(18);
    const view = new DataView(bytes);
    view.setBigUint64(0, BigInt(id), false);
    view.setUint16(8, width, false);
    view.setUint16(10, height, false);
    view.setUint16(12, generation, false);
    view.setUint16(14, 0, false);
    view.setUint8(16, 0xff);
    view.setUint8(17, 0xd8);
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
    socket.frame(1, 1);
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
    socket.frame(2, 2, 800, 800);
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

it("解码忙时只保留最新一帧且不提前回 ack，旧代帧直接丢弃并回 ack", async () => {
  vi.stubGlobal("WebSocket", TestSocket);
  const resolvers: Array<(bitmap: ImageBitmap) => void> = [];
  vi.stubGlobal(
    "createImageBitmap",
    vi.fn(
      () =>
        new Promise<ImageBitmap>((resolve) => {
          resolvers.push(resolve);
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
    socket.frame(1, 2);
    // 比当前 generation(2) 更旧的帧(1)立刻丢弃并回 ack，不进入解码
    socket.frame(99, 1);
    socket.frame(2, 2);
    socket.frame(3, 2);
  });
  expect(resolvers).toHaveLength(1);
  expect(socket.send).toHaveBeenCalledTimes(1);
  expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: "ack", frame_id: 99 }));

  const frame1 = { width: 1280, height: 800, close: vi.fn() } as unknown as ImageBitmap;
  act(() => {
    resolvers[0](frame1);
  });
  await waitFor(() => expect(resolvers).toHaveLength(2));
  expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: "ack", frame_id: 1 }));

  const frame3 = { width: 1280, height: 800, close: vi.fn() } as unknown as ImageBitmap;
  act(() => {
    resolvers[1](frame3);
  });
  await waitFor(() =>
    expect(socket.send).toHaveBeenCalledWith(JSON.stringify({ type: "ack", frame_id: 3 })),
  );
  expect(draw).toHaveBeenCalledTimes(2);
  unmount();
});

it("页面切后台时断开 Screencast 且不重连，切回前台后立刻重连并保留画布", async () => {
  vi.stubGlobal("WebSocket", TestSocket);
  const visibility = vi.spyOn(document, "visibilityState", "get");
  visibility.mockReturnValue("hidden");
  vi.stubGlobal(
    "createImageBitmap",
    vi.fn(async () => ({ width: 800, height: 600, close: vi.fn() }) as unknown as ImageBitmap),
  );

  const { result, unmount } = renderHook(() => useBrowserStream("test"));
  const canvas = document.createElement("canvas");
  canvas.getContext = vi.fn(() => ({ drawImage: vi.fn() })) as unknown as typeof canvas.getContext;
  result.current.canvasRef.current = canvas;
  // 挂载时处于后台：绝不建立 WS 连接触发 Screencast。
  expect(TestSocket.instances).toHaveLength(0);

  act(() => {
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(TestSocket.instances).toHaveLength(1);
  const first = TestSocket.instances[0];
  act(() => {
    first.onopen?.();
    first.state("one", 800);
    first.frame(1, 1);
  });
  await waitFor(() => expect(result.current.hasFrame).toBe(true));

  // 切到后台：立刻断开连接，但保留已绘制帧避免切回时闪白。
  act(() => {
    visibility.mockReturnValue("hidden");
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(first.readyState).toBe(3);
  expect(result.current.connected).toBe(false);
  expect(result.current.hasFrame).toBe(true);

  // 切回前台：立即重新建连，收到同页签 state 不重置 hasFrame。
  act(() => {
    visibility.mockReturnValue("visible");
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(TestSocket.instances).toHaveLength(2);
  const second = TestSocket.instances[1];
  act(() => {
    second.onopen?.();
    second.state("one", 800);
    second.onmessage?.({ data: JSON.stringify({ type: "css_cursor", cursor: "pointer" }) });
    second.onmessage?.({
      data: JSON.stringify({
        type: "dialog_open",
        dialog: {
          id: "dlg_1",
          dialog_type: "confirm",
          message: "Continue?",
          default_prompt: "",
          url: "https://example.com",
          has_browser_handler: false,
        },
      }),
    });
  });
  expect(result.current.connected).toBe(true);
  expect(result.current.hasFrame).toBe(true);
  expect(useBrowser.getState().bySession.test?.cssCursor).toBe("pointer");
  expect(useBrowser.getState().bySession.test?.pendingDialog?.id).toBe("dlg_1");
  unmount();
  visibility.mockRestore();
});
