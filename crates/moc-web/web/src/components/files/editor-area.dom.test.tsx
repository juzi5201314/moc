import { act, fireEvent, render, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import type { FileTarget } from "@/lib/file-target";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rawFileUrl } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import { openFile, useFiles } from "@/store/files";
import { usePanel } from "@/store/panel";
import { FileTabView } from "./editor-area";

// 模拟生产构建的 CJS 默认导入形态，避免 Vitest 的 SSR 解包掩盖浏览器崩溃。
vi.mock("ansi-to-react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("ansi-to-react")>();
  return { default: { default: actual.default } };
});

it("打开后台任务日志可渲染生产形态的 ANSI 组件且不发送会话控制请求", async () => {
  const target: FileTarget = { kind: "resource", uri: "artifact://jobs/job_1.log" };
  const initialFiles = useFiles.getState();
  const initialPanel = usePanel.getState();
  const content = "\u001b[31m构建失败\u001b[0m\n详细日志";
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "resource/list") return { entries: [] };
    if (method === "resource/read") {
      return { content, encoding: "utf8", size: content.length, truncated: false };
    }
    throw new Error(`意外的 RPC：${method}`);
  });
  const view = render(<FileTabView sessionId="job-log-panel" target={target} />, {
    wrapper: TooltipProvider,
  });
  try {
    await act(async () => openFile("job-log-panel", target));
    const error = await view.findByText("构建失败");
    expect(error.getAttribute("style")).toContain("color:");
    expect(view.container.querySelector("pre")?.textContent).toBe("构建失败\n详细日志");
    expect(call).toHaveBeenCalledWith("resource/read", {
      session_id: "job-log-panel",
      uri: target.uri,
    });
    expect(
      call.mock.calls.every(([method]) => method === "resource/read" || method === "resource/list"),
    ).toBe(true);
  } finally {
    view.unmount();
    call.mockRestore();
    useFiles.setState(initialFiles);
    usePanel.setState(initialPanel);
  }
});

it("侧栏本地图片与会话图片共用灯箱，切换文件关闭旧预览", async () => {
  clearRefInspectCache();
  const targets: FileTarget[] = [
    { kind: "fs", path: "/tmp/截图 #1.png" },
    { kind: "resource", uri: "artifact://browser/screenshot.png" },
  ];
  useFiles.setState({
    bySession: {
      "image-panel": {
        root: "workspace",
        expanded: {},
        nodes: {},
        loading: {},
        stackedView: "editor",
        tabs: targets.map((target) => ({
          target,
          preview: false,
          loading: false,
          encoding: "binary",
          size: 2048,
          truncated: false,
          lineNonce: 0,
        })),
      },
    },
  });
  const call = vi.spyOn(rpc, "call").mockResolvedValue({
    refs: [
      { kind: "artifact", label: "screenshot.png", detail: "/session/browser/screenshot.png" },
    ],
  });
  const view = render(<FileTabView sessionId="image-panel" target={targets[0]} />, {
    wrapper: TooltipProvider,
  });
  try {
    const image = await view.findByRole("img");
    expect(image.getAttribute("src")).toBe(rawFileUrl("/tmp/截图 #1.png"));
    fireEvent.click(image);
    expect(view.getByRole("dialog").querySelector("img")?.getAttribute("src")).toBe(
      rawFileUrl("/tmp/截图 #1.png"),
    );

    view.rerender(<FileTabView sessionId="image-panel" target={targets[1]} />);
    await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
    const resourceImage = await view.findByRole("img");
    expect(resourceImage.getAttribute("src")).toBe(rawFileUrl("/session/browser/screenshot.png"));
    expect(call).toHaveBeenCalledWith("resource/inspect", {
      session_id: "image-panel",
      refs: ["artifact://browser/screenshot.png"],
    });
    fireEvent.click(resourceImage);
    const dialog = view.getByRole("dialog");
    expect(dialog.querySelector("img")?.getAttribute("src")).toBe(
      rawFileUrl("/session/browser/screenshot.png"),
    );
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(view.queryByRole("dialog")).toBeNull());
  } finally {
    view.unmount();
    call.mockRestore();
    clearRefInspectCache();
    useFiles.setState({ bySession: {} });
  }
});
