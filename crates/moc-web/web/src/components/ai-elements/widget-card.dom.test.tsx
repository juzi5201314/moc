import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { FileTabView } from "@/components/files/editor-area";
import { TooltipProvider } from "@/components/ui/tooltip";
import { t } from "@/lib/i18n";
import { useComposer } from "@/store/composer";
import { useFiles } from "@/store/files";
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

  it.each([false, true])(
    "聊天、全屏、右栏、导出一致遵守创意根标记，Tailwind=%s",
    async (tailwind) => {
      const sessionId = "widget-entries";
      const target = { kind: "resource" as const, uri: "artifact://widgets/demo.html" };
      const content =
        '<html class="dark retro" data-theme="synthwave" data-moc-design="creative"' +
        (tailwind ? ' data-moc-tailwind="true"' : "") +
        "><body>Demo</body></html>";
      const file = { content, encoding: "utf8" as const, size: content.length, truncated: false };
      rpcCallMock.mockResolvedValueOnce({ ...file, modified_ms: 100 });
      const writes: string[] = [];
      const blob = vi.spyOn(globalThis, "Blob").mockImplementation(function (this: Blob, parts) {
        writes.push(String(parts?.[0]));
        return this;
      });
      const link = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
      const create = Object.getOwnPropertyDescriptor(URL, "createObjectURL");
      const revoke = Object.getOwnPropertyDescriptor(URL, "revokeObjectURL");
      Object.defineProperties(URL, {
        createObjectURL: { value: () => "blob:test", configurable: true },
        revokeObjectURL: { value: () => {}, configurable: true },
      });
      function capture(frame: HTMLIFrameElement) {
        const source = { postMessage: vi.fn() } as unknown as Window;
        Object.defineProperty(frame, "contentWindow", { value: source, configurable: true });
        const id = frame.src.split("#")[1];
        act(() => {
          window.dispatchEvent(
            new MessageEvent("message", {
              source,
              data: { channel: "moc-widget", id, type: "ready" },
            }),
          );
        });
        return vi.mocked(source.postMessage).mock.calls[0][0].html as string;
      }
      const chat = render(
        <WidgetCard code="" complete sessionId={sessionId} src={target.uri} tailwind={!tailwind} />,
        { wrapper: TooltipProvider },
      );
      try {
        const inline = capture(
          await waitFor(() => {
            const frame = chat.container.querySelector("iframe");
            if (!frame) throw new Error("等待内联组件");
            return frame;
          }),
        );
        fireEvent.click(chat.getByRole("button", { name: t("widget.export") }));
        fireEvent.click(chat.getByRole("button", { name: t("widget.fullscreen") }));
        const full = capture(
          await waitFor(() => {
            const frame = document.querySelector<HTMLIFrameElement>('[role="dialog"] iframe');
            if (!frame) throw new Error("等待全屏组件");
            return frame;
          }),
        );
        chat.unmount();
        useFiles.setState({
          bySession: {
            [sessionId]: {
              root: "workspace",
              expanded: {},
              nodes: {},
              loading: {},
              stackedView: "editor",
              tabs: [{ ...file, target, preview: false, loading: false, lineNonce: 0 }],
            },
          },
        });
        const side = render(<FileTabView sessionId={sessionId} target={target} />, {
          wrapper: TooltipProvider,
        });
        const panel = capture(side.container.querySelector("iframe") as HTMLIFrameElement);
        fireEvent.click(side.getByRole("button", { name: t("widget.export") }));
        side.unmount();
        expect(writes).toHaveLength(2);
        for (const html of [inline, full, panel, ...writes]) {
          expect(html.includes('class="dark retro" data-theme="synthwave"')).toBe(true);
          expect(/id="moc-widget-(theme|fonts|tailwind-config)"|@layer moc-base/.test(html)).toBe(
            false,
          );
          expect(html.match(/id="moc-widget-tailwind"/g)?.length ?? 0).toBe(Number(tailwind));
        }
      } finally {
        chat.unmount();
        useFiles.setState({ bySession: {} });
        blob.mockRestore();
        link.mockRestore();
        for (const [key, descriptor] of [
          ["createObjectURL", create],
          ["revokeObjectURL", revoke],
        ] as const) {
          if (descriptor) Object.defineProperty(URL, key, descriptor);
          else Reflect.deleteProperty(URL, key);
        }
      }
    },
  );

  it("只接收当前预览的受限诊断，点击后才追加修复请求", () => {
    vi.stubGlobal("IntersectionObserver", undefined);
    const sessionId = "ses-repair";
    useComposer.getState().setText(sessionId, "draft");
    const view = render(
      <WidgetCard
        code="<div>demo</div>"
        position={{ message: "m12", fence: 2 }}
        complete
        sessionId={sessionId}
      />,
    );
    const frame = view.container.querySelector("iframe") as HTMLIFrameElement;
    const post = vi.fn();
    const source = { postMessage: post } as unknown as Window;
    Object.defineProperty(frame, "contentWindow", { value: source, configurable: true });
    const id = frame.src.split("#")[1];
    const emit = (type: string, payload: object = {}, sender = source) =>
      act(() => {
        window.dispatchEvent(
          new MessageEvent("message", {
            source: sender,
            data: { channel: "moc-widget", id, type, ...payload },
          }),
        );
      });
    emit("ready");
    emit("painted", { height: 150 });
    const version = post.mock.calls.find(([data]) => data.type === "inspect")?.[0].version;
    expect(version).toBeGreaterThan(0);
    const diagnosis = { version, partial: false, issues: [["clip", 3]] };
    const label = t("widget.fix_with_agent");
    emit("diagnostics", diagnosis, window);
    emit("diagnostics", { ...diagnosis, version: version - 1 });
    emit("diagnostics", { ...diagnosis, text: "untrusted" });
    expect(view.queryByText(label)).toBeNull();
    emit("diagnostics", diagnosis);
    expect(useComposer.getState().drafts[sessionId].text).toBe("draft");
    fireEvent.click(view.getByText(label));
    const draft = useComposer.getState().drafts[sessionId].text;
    expect(draft.startsWith("draft\n\n")).toBe(true);
    expect(draft).toContain("m12");
    expect(draft).toContain("#3");
    expect(draft).not.toContain("untrusted");
    act(() => useTranscript.setState({ bySession: { [sessionId]: { readOnly: true } as never } }));
    expect(view.queryByText(label)).toBeNull();
    expect(rpcCallMock).not.toHaveBeenCalled();
    view.unmount();
    vi.unstubAllGlobals();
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
