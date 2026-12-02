import { fireEvent, render, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import type { FileTarget } from "@/lib/file-target";
import { clearRefInspectCache } from "@/lib/ref-inspect";
import { rawFileUrl } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import { useFiles } from "@/store/files";
import { FileTabView } from "./editor-area";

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
