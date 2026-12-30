import { expect, it, vi } from "vitest";
import { clientListeners, rpc } from "@/protocol/client";
import type { WebStateDocument } from "@/protocol/types";
import { usePrefs } from "./prefs";

it("工作过程折叠偏好随 Web 设置读写，缺省时仅折叠之前的轮次", async () => {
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
    usePrefs.getState().set({ workCollapse: "never" });
    await vi.waitFor(() =>
      expect(call).toHaveBeenCalledWith("web/state_save", {
        revision: "1",
        state: expect.objectContaining({ work_collapse: "never" }),
      }),
    );
    doc.revision = "3";
    doc.state.work_collapse = "all";
    connect();
    await vi.waitFor(() => expect(usePrefs.getState().workCollapse).toBe("all"));
  } finally {
    call.mockRestore();
  }
});
