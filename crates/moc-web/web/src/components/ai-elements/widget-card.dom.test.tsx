import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useComposer } from "@/store/composer";
import { useTranscript } from "@/store/transcript";
import { useWidgetArtifacts } from "@/store/widget-artifacts";

const { rpcCallMock, rpcListeners } = vi.hoisted(() => ({
  rpcCallMock: vi.fn(),
  rpcListeners: new Map<string, Set<(params: unknown) => void>>(),
}));

vi.mock("@/protocol/client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/protocol/client")>()),
  rpc: {
    call: (...args: unknown[]) => rpcCallMock(...args),
    onRequest: vi.fn(),
    on: (method: string, handler: (params: unknown) => void) => {
      let set = rpcListeners.get(method);
      if (!set) {
        set = new Set();
        rpcListeners.set(method, set);
      }
      set.add(handler);
      return () => set.delete(handler);
    },
  },
  clientListeners: { ready: new Set(), status: new Set(), handshakeError: new Set() },
}));

vi.mock("sonner", () => ({
  toast: {
    success: vi.fn(),
    error: vi.fn(),
  },
}));

import { WIDGET_INTERACTIVE_GROW_EVENT, WidgetCard } from "./widget-card";

function emitSessionUpdate(sessionId: string, update: unknown) {
  const listeners = rpcListeners.get("session/update");
  if (!listeners) return;
  for (const fn of listeners) {
    fn({ session_id: sessionId, update });
  }
}

describe("WidgetCard 柔和画布、桥接协议与 artifact 热更新", () => {
  beforeEach(() => {
    rpcCallMock.mockReset();
    useWidgetArtifacts.setState({ entries: {} });
    useComposer.setState({ drafts: {} });
    useTranscript.setState({ bySession: {} });
  });

  it("默认 flush 态渲染柔和画布与精简眉标，收到 painted 后显影并响应 fill-prompt 与只读拦截", async () => {
    const postSpy = vi.fn();
    const fakeWindow = { postMessage: postSpy } as unknown as Window;

    const view = render(
      <WidgetCard code="<div>hello</div>" title="Demo" complete sessionId="ses-1" />,
    );

    const iframe = view.container.querySelector("iframe") as HTMLIFrameElement;
    expect(iframe).not.toBeNull();
    expect(iframe.title).toBe("Demo");
    expect(iframe.className).toContain("bg-transparent");
    expect(iframe.className).toContain("opacity-0");
    // Flush 模式走柔和发丝画布而非外层 border-border 卡片壳；眉标只留 Interactive 徽标不展冗长标题。
    expect(view.container.querySelector(".border-border")).toBeNull();
    const stage = view.container.querySelector('[data-widget-stage="flush"]');
    expect(stage).not.toBeNull();
    expect(stage?.className).toContain("bg-widget-stage");
    expect(stage?.className).toContain("ring-border-subtle");
    const badge = view.container.querySelector('[data-slot="badge"]');
    expect(badge?.textContent).toBe("Interactive");
    expect(view.container.textContent).not.toContain("Demo");

    const id = iframe.getAttribute("src")?.split("#")[1] ?? "";
    Object.defineProperty(iframe, "contentWindow", { value: fakeWindow, configurable: true });

    // 握手 ready → 宿主回发 render
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { channel: "moc-widget", id, type: "ready" },
          source: fakeWindow,
        }),
      );
    });
    expect(postSpy).toHaveBeenCalledWith(
      expect.objectContaining({ channel: "moc-widget", id, type: "render" }),
      "*",
    );

    // 收到 painted → 更新实测高度并显影；短小组件紧贴实测高度，桌面宽屏支持至 800px
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { channel: "moc-widget", id, type: "painted", height: 56 },
          source: fakeWindow,
        }),
      );
    });
    expect(iframe.className).toContain("opacity-100");
    expect(iframe.style.height).toBe("56px");

    await act(async () => {
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { channel: "moc-widget", id, type: "resize", height: 760 },
          source: fakeWindow,
        }),
      );
    });
    expect(iframe.style.height).toBe("760px");

    // 光标停在 iframe 内：变高立即生效并冒泡通知会话列表，缩矮推迟到光标离开，阻断悬停与滚动的反馈环
    const growSpy = vi.fn();
    view.container.addEventListener(WIDGET_INTERACTIVE_GROW_EVENT, growSpy);
    const sendBridge = (payload: Record<string, unknown>) =>
      act(async () => {
        window.dispatchEvent(
          new MessageEvent("message", {
            data: { channel: "moc-widget", id, ...payload },
            source: fakeWindow,
          }),
        );
      });
    // 1) iframe 元素 pointerenter / pointerleave
    fireEvent.pointerEnter(iframe);
    await sendBridge({ type: "resize", height: 780 });
    expect(iframe.style.height).toBe("780px");
    expect(growSpy).toHaveBeenCalledTimes(1);
    await sendBridge({ type: "resize", height: 300 });
    expect(iframe.style.height).toBe("780px");
    act(() => {
      fireEvent.pointerLeave(iframe);
    });
    expect(iframe.style.height).toBe("300px");
    expect(growSpy).toHaveBeenCalledTimes(1);

    // 2) 桥接 pointer 消息（不经由父页面 pointerenter/pointerleave）
    await sendBridge({ type: "pointer", inside: true });
    await sendBridge({ type: "resize", height: 520 });
    expect(iframe.style.height).toBe("520px");
    expect(growSpy).toHaveBeenCalledTimes(2);
    await sendBridge({ type: "resize", height: 260 });
    expect(iframe.style.height).toBe("520px");
    await sendBridge({ type: "pointer", inside: false });
    expect(iframe.style.height).toBe("260px");

    // 3) 离开事件丢失时由父文档 pointermove 触发收回（iframe 自身上的移动不误判）
    await sendBridge({ type: "pointer", inside: true });
    await sendBridge({ type: "resize", height: 420 });
    await sendBridge({ type: "resize", height: 220 });
    expect(iframe.style.height).toBe("420px");
    act(() => {
      fireEvent.pointerMove(iframe);
    });
    expect(iframe.style.height).toBe("420px");
    act(() => {
      fireEvent.pointerMove(document.body);
    });
    expect(iframe.style.height).toBe("220px");

    // 桥接 fill-prompt → 填入输入框草稿并 ack(ok: true)
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { channel: "moc-widget", id, type: "fill-prompt", reqId: 7, text: "选用方案 A" },
          source: fakeWindow,
        }),
      );
    });
    expect(useComposer.getState().drafts["ses-1"]?.text).toBe("选用方案 A");
    expect(postSpy).toHaveBeenCalledWith(
      { channel: "moc-widget", id, type: "ack", reqId: 7, ok: true },
      "*",
    );

    // 只读会话下拒绝 fill-prompt（ack ok: false）
    await act(async () => {
      useTranscript.setState({
        bySession: {
          "ses-1": { readOnly: true } as never,
        },
      });
    });
    await act(async () => {
      window.dispatchEvent(
        new MessageEvent("message", {
          data: { channel: "moc-widget", id, type: "fill-prompt", reqId: 8, text: "不应写入" },
          source: fakeWindow,
        }),
      );
    });
    expect(useComposer.getState().drafts["ses-1"]?.text).toBe("选用方案 A");
    expect(postSpy).toHaveBeenCalledWith(
      { channel: "moc-widget", id, type: "ack", reqId: 8, ok: false },
      "*",
    );
  });

  it("src 指向 artifact://widgets/*.html 时走 resource/read 加载，并在 edit 完成后热更新", async () => {
    rpcCallMock.mockResolvedValueOnce({
      encoding: "utf8",
      size: 15,
      modified_ms: 100,
      truncated: false,
      content: "<div>v1</div>",
    });

    const view = render(
      <WidgetCard
        code=""
        src="artifact://widgets/demo.html"
        title="Demo"
        complete
        sessionId="ses-2"
      />,
    );

    await waitFor(() => {
      expect(view.container.querySelector("iframe")).not.toBeNull();
    });
    expect(rpcCallMock).toHaveBeenCalledWith("resource/read", {
      session_id: "ses-2",
      uri: "artifact://widgets/demo.html",
    });

    // 切到 Code 视图能看到 v1；再触发 tool_finished(edit) 应热更新为 v2。
    const codeBtn = view.container.querySelector('button[aria-label="Code"]') as HTMLButtonElement;
    fireEvent.click(codeBtn);
    await waitFor(() => {
      expect(view.container.textContent).toContain("v1");
    });

    rpcCallMock.mockResolvedValueOnce({
      encoding: "utf8",
      size: 15,
      modified_ms: 200,
      truncated: false,
      content: "<div>v2</div>",
    });

    await act(async () => {
      emitSessionUpdate("ses-2", {
        type: "tool_finished",
        name: "edit",
        status: "completed",
        diff: { files: [{ path: "artifact://widgets/demo.html", hunks: [] }] },
      });
    });

    await waitFor(() => {
      expect(view.container.textContent).toContain("v2");
    });
  });
});
