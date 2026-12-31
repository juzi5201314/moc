import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { WorktreeEntry } from "@/protocol/types";
import { useTabs } from "@/store/tabs";
import { useWorktrees } from "@/store/worktrees";
import { SwarmWorktrees } from "./swarm-worktrees";

const lang = useI18n.getState().locale;
const tabs = useTabs.getState();
const worktrees = useWorktrees.getState();

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useTabs.setState(tabs);
  useWorktrees.setState(worktrees);
  useI18n.setState({ locale: lang });
});

function View() {
  const entries = useWorktrees((s) => s.entries);
  return <SwarmWorktrees entries={entries} />;
}
it("预览不删除，确认后只从盘点中移除成功项，并保留跳过和失败的原因", async () => {
  useI18n.setState({ locale: "zh" });
  useTabs.setState({ active: "root" });
  const rows = ["a", "b", "c"].map((id) => ({
    id,
    path: `/test/${id}`,
    branch: "",
    disk_bytes: 100,
    swarm: { session_id: "root", task: id, swarm_id: "s", state: "leftover", transferred: false },
  })) as WorktreeEntry[];
  const items = rows.map((row) => ({
    ...row,
    task: row.id,
    status: "ready",
    reason: "",
    changes: [`change-${row.id}`],
  }));
  const call = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce({ token: "preview", items })
    .mockResolvedValueOnce({
      items: items.map((item, i) => ({
        ...item,
        status: ["skipped", "failed", "success"][i],
        reason: ["changed", "locked", ""][i],
      })),
    })
    .mockResolvedValue({ worktrees: rows.slice(0, 2), warnings: { total_disk_bytes: 200 } });
  useWorktrees.setState({ entries: rows, totalDiskBytes: 300 });
  const view = render(<View />);
  fireEvent.click(view.getByText("清理本会话全部遗留树"));
  await view.findByText("change-a");
  expect(call).toHaveBeenCalledTimes(1);
  expect(useWorktrees.getState().totalDiskBytes).toBe(300);
  fireEvent.click(view.getByText("确认丢弃改动并清理"));
  await waitFor(() => expect(useWorktrees.getState().totalDiskBytes).toBe(200));
  expect(call.mock.calls[1]).toEqual([
    "workspace/swarm_cleanup",
    { action: "confirm", session_id: "root", token: "preview", ids: ["a", "b", "c"] },
  ]);
  expect(view.getByText(/已跳过 changed/)).toBeTruthy();
  expect(view.getByText(/失败 locked/)).toBeTruthy();
  expect(view.getByText(/c · 成功/)).toBeTruthy();
  expect(useWorktrees.getState().entries.map((r) => r.id)).toEqual(["a", "b"]);
});
