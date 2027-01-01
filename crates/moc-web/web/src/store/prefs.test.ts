import { expect, it, vi } from "vitest";
import { clientListeners, rpc } from "@/protocol/client";
import type { WebStateDocument } from "@/protocol/types";
import { usePrefs } from "./prefs";

it("工作过程折叠与工作区自动排序偏好随 Web 设置读写，缺失字段采用默认值", async () => {
  const doc: WebStateDocument = { revision: "1", exists: true, state: {} };
  const call = vi.spyOn(rpc, "call").mockImplementation(async (method) => {
    if (method === "web/state") return doc;
    return { revision: "2", exists: true, state: {} };
  });
  const connect = () => {
    for (const ready of clientListeners.ready) {
      ready({ protocol_version: "2.0", server: { name: "moc", version: "0.0.0" } });
    }
  };
  try {
    connect();
    await vi.waitFor(() => expect(usePrefs.getState().loaded).toBe(true));
    expect(usePrefs.getState().workCollapse).toBe("previous");
    expect(usePrefs.getState().autoSortWorkspaces).toBe(false);
    usePrefs.getState().set({ workCollapse: "never", autoSortWorkspaces: true });
    await vi.waitFor(() =>
      expect(call).toHaveBeenCalledWith("web/state_save", {
        revision: "1",
        state: expect.objectContaining({ work_collapse: "never", auto_sort_workspaces: true }),
      }),
    );
    usePrefs.setState({ autoSortWorkspaces: false });
    doc.revision = "3";
    doc.state.work_collapse = "all";
    doc.state.auto_sort_workspaces = true;
    connect();
    await vi.waitFor(() => expect(usePrefs.getState().workCollapse).toBe("all"));
    expect(usePrefs.getState().autoSortWorkspaces).toBe(true);
  } finally {
    call.mockRestore();
  }
});
