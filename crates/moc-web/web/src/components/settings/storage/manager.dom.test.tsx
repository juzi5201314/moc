import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { SessionStorage, SettingsDocument, StorageReport } from "@/protocol/types";
import { StorageManager } from "./manager";

const locale = useI18n.getState().locale;
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useI18n.setState({ locale });
});

it("先选择会话再调整清理类别，只提交确认过的分组并重新统计", async () => {
  useI18n.setState({ locale: "zh" });
  const doc: SettingsDocument = {
    fields: [],
    document: {},
    defaults: {},
    effective: {},
    inherited: {},
    model_template: {},
    provider_template: {},
    path: "test",
    revision: "1",
  };
  const item: SessionStorage = {
    id: "one",
    title: "回归测试",
    cwd: "/sample",
    updated_at_ms: 1,
    protected: false,
    busy: false,
    history: 40,
    attachments: 10,
    logs: 20,
    outputs: 30,
    cleanup: [
      { kind: "outputs", token: "output", count: 1, bytes: 30 },
      { kind: "logs", token: "log", count: 2, bytes: 20 },
    ],
  };
  const report: StorageReport = {
    sessions: [
      item,
      {
        ...item,
        id: "two",
        title: "另一个会话",
        cleanup: [{ kind: "logs", token: "other", count: 2, bytes: 20 }],
      },
      { ...item, id: "three", title: "已保护的会话", protected: true, cleanup: [] },
    ],
    enabled: true,
    artifacts_days: 30,
    logs_days: 14,
    samples: [{ at_ms: 1, bytes: 300 }],
  };
  const result = {
    kind: "maintenance",
    data: { storage: report, applied: false, removed: [], bytes: 0, protected: 0 },
  };
  const calls = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce(result)
    .mockResolvedValueOnce({
      kind: "maintenance",
      data: { applied: true, bytes: 20, removed: ["a", "b"], protected: 0 },
    })
    .mockResolvedValueOnce(result);
  render(<StorageManager doc={doc} />);
  expect(calls).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "管理空间" }));
  const check = await screen.findByRole("checkbox", { name: "回归测试" });
  expect(screen.getByRole("checkbox", { name: "已保护的会话" }).hasAttribute("disabled")).toBe(
    true,
  );
  fireEvent.click(check);
  fireEvent.click(screen.getByRole("button", { name: "查看可清理项" }));
  const modal = within(screen.getByRole("dialog", { name: "查看可清理项" }));
  expect(modal.queryByText("另一个会话")).toBeNull();
  expect(modal.getByRole("button", { name: "确认清理（50 B）" })).toBeTruthy();
  fireEvent.click(modal.getByRole("checkbox", { name: "工具产物" }));
  expect(calls).toHaveBeenCalledTimes(1);
  fireEvent.click(modal.getByRole("button", { name: "确认清理（20 B）" }));
  await waitFor(() => expect(calls).toHaveBeenCalledTimes(3));
  expect(calls).toHaveBeenNthCalledWith(2, "config/manage", {
    action: "clean_storage",
    tokens: ["log"],
  });
  expect(calls).toHaveBeenLastCalledWith("config/manage", { action: "session_storage" });

  fireEvent.click(await screen.findByRole("checkbox", { name: "回归测试" }));
  fireEvent.click(screen.getByRole("button", { name: "删除会话" }));
  const removal = within(screen.getByRole("dialog", { name: "删除 1 个会话？" }));
  const remove = removal.getByRole("button", { name: "删除会话" });
  expect(remove.hasAttribute("disabled")).toBe(true);
  fireEvent.click(removal.getByRole("checkbox"));
  expect(remove.hasAttribute("disabled")).toBe(false);
  fireEvent.click(removal.getByRole("button", { name: "Cancel" }));
  expect(calls).toHaveBeenCalledTimes(3);
});
