import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useI18n } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import type { SessionStorage, SettingsDocument, StorageReport } from "@/protocol/types";
import { StorageManager } from "./manager";
import { useStorage } from "./storage-store";

const locale = useI18n.getState().locale;
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useStorage.setState(useStorage.getInitialState());
  useI18n.setState({ locale });
});

beforeEach(() => useI18n.setState({ locale: "zh" }));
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

function confirmDelete(count: number) {
  fireEvent.click(screen.getByRole("button", { name: "删除会话" }));
  const modal = within(screen.getByRole("dialog", { name: `删除 ${count} 个会话？` }));
  fireEvent.click(modal.getByRole("checkbox"));
  fireEvent.click(modal.getByRole("button", { name: "删除会话" }));
}

it("先选择会话再调整清理类别，只提交确认过的分组并重新统计", async () => {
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

it("长列表按视口渲染，滚到中段删除后保留位置，重开复用统计，手动刷新才重扫", async () => {
  const sessions = Array.from({ length: 330 }, (_, i) => ({
    ...item,
    id: `id-${i}`,
    title: `会话 ${i}`,
    cwd: `/ws-${i % 7}`,
  }));
  const calls = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce({
      ...result,
      data: { ...result.data, storage: { ...report, sessions } },
    })
    .mockResolvedValueOnce({})
    .mockResolvedValueOnce(result);
  const view = render(<StorageManager doc={doc} />);
  fireEvent.click(screen.getByRole("button", { name: "管理空间" }));
  const list = await screen.findByRole("list", { name: "按会话" });
  expect(within(list).getAllByRole("listitem").length).toBeLessThan(24);
  expect(screen.queryByText("会话 200")).toBeNull();
  const viewport = list.parentElement;
  if (!viewport) throw new Error("缺少滚动容器");
  fireEvent.scroll(viewport, { target: { scrollTop: 54 * 200 } });
  fireEvent.click(await screen.findByRole("checkbox", { name: "会话 200" }));
  confirmDelete(1);
  await screen.findByText("329 个会话 · 7 个工作区");
  expect(calls).toHaveBeenLastCalledWith("session/delete", {
    session_id: "id-200",
    worktree_action: "keep",
  });
  expect(viewport.scrollTop).toBe(54 * 200);
  expect(within(list).getByText("会话 201")).toBeTruthy();
  expect(screen.queryByText("会话 200")).toBeNull();
  fireEvent.change(screen.getByRole("searchbox"), { target: { value: "会话 329" } });
  expect(screen.getByText("会话 329")).toBeTruthy();
  view.unmount();
  render(<StorageManager doc={doc} />);
  fireEvent.click(screen.getByRole("button", { name: "管理空间" }));
  expect(screen.getByText("329 个会话 · 7 个工作区")).toBeTruthy();
  expect(calls).toHaveBeenCalledTimes(2);
  fireEvent.click(screen.getByRole("button", { name: "按工作区" }));
  const workspaces = screen.getByRole("list", { name: "按工作区" });
  fireEvent.click(within(workspaces).getByText("/ws-0"));
  fireEvent.click(screen.getByRole("checkbox", { name: "全选筛选结果中可操作的会话" }));
  expect(screen.getByText(/已选 48 个/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "重新统计" }));
  await screen.findByText("3 个会话 · 1 个工作区");
  expect(calls).toHaveBeenCalledTimes(3);
});

it("检查引用期间可以全选筛选结果，部分删除失败和迟到的扫描响应都不回滚已删除的行", async () => {
  const scan = Promise.withResolvers<typeof result>();
  const notifications = vi.spyOn(rpc, "on");
  const calls = vi
    .spyOn(rpc, "call")
    .mockReturnValueOnce(scan.promise)
    .mockResolvedValueOnce({})
    .mockRejectedValueOnce(new Error("锁定"));
  render(<StorageManager doc={doc} />);
  fireEvent.click(screen.getByRole("button", { name: "管理空间" }));
  const usage = notifications.mock.calls.find(([name]) => name === "storage/usage")?.[1] as (
    report: StorageReport,
  ) => void;
  act(() => usage({ ...report, sessions: report.sessions.map((s) => ({ ...s, cleanup: [] })) }));
  expect(screen.getByText("正在检查可清理项…")).toBeTruthy();
  fireEvent.click(screen.getByRole("checkbox", { name: "全选筛选结果中可操作的会话" }));
  confirmDelete(2);
  await screen.findByText("2 个会话 · 1 个工作区");
  await act(async () => scan.resolve(result));
  expect(screen.queryByText("回归测试")).toBeNull();
  expect(screen.getByText("另一个会话")).toBeTruthy();
  expect(screen.getByText("可释放 20 B")).toBeTruthy();
  expect(useStorage.getState().report?.samples.at(-1)?.bytes).toBe(200);
  expect(calls).toHaveBeenCalledTimes(3);
});
