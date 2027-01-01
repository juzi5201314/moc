import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { WorkspaceSidebar } from "@/components/sidebar/workspace-sidebar";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useI18n } from "@/lib/i18n";
import { type UpdateStatus, useUpdates } from "@/store/updates";
import UpdateDialog from "./update-dialog";

const offer: UpdateStatus = {
  current: "0.1.0",
  phase: "available",
  autoCheck: true,
  target: "v0.3.0",
  total: 1048576,
  downloaded: 0,
  bytesPerSecond: 0,
  error: null,
  active: 0,
  jobs: 0,
  terminals: 0,
  restarting: false,
};
const initial = useUpdates.getState();
const locale = useI18n.getState().locale;
const fetchMock = vi.fn(async (_url: string, init?: RequestInit) =>
  init?.method === "POST"
    ? new Response(null, { status: 202 })
    : Response.json([
        { tag: "v0.3.0", body: "Newer **release** ![test](https://example.org/a.png)" },
        { tag: "v0.2.0", body: "Intermediate release" },
      ]),
);

beforeEach(() => {
  fetchMock.mockClear();
  vi.stubGlobal("fetch", fetchMock);
  useI18n.setState({ locale: "zh" });
  useUpdates.setState({ connected: true, status: offer });
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useUpdates.setState(initial, true);
  useI18n.setState({ locale });
});

it("底栏打开多版更新记录；收起弹窗不影响下载，且不加载发布说明中的外部图片", async () => {
  render(
    <TooltipProvider>
      <WorkspaceSidebar />
      <UpdateDialog />
    </TooltipProvider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "新版本 v0.3.0" }));
  expect(await screen.findByText("Intermediate release")).toBeTruthy();
  expect(screen.getByRole("dialog").querySelector("img")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "立即更新" }));
  await waitFor(() => expect(useUpdates.getState().pending).toBeNull());
  expect(fetchMock).toHaveBeenCalledWith(
    "/updates",
    expect.objectContaining({
      body: JSON.stringify({ action: "install", target: offer.target }),
    }),
  );
  act(() =>
    useUpdates.setState({
      status: { ...offer, phase: "downloading", downloaded: 524288, bytesPerSecond: 1048576 },
    }),
  );
  expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("50");
  expect(screen.getByText("1.0 MB/s")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "收起到侧栏" }));
  expect(screen.getByRole("button", { name: "下载中 50%" })).toBeTruthy();
  act(() => useUpdates.setState({ status: { ...offer, phase: "ready" } }));
  expect(screen.getByRole("button", { name: "重启生效" })).toBeTruthy();
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("活动任务阻止重启，终端和后台作业须在当前数量下二次确认", async () => {
  const status: UpdateStatus = { ...offer, phase: "ready", terminals: 1, jobs: 2 };
  useUpdates.setState({ open: true, status: { ...status, active: 1 } });
  render(<UpdateDialog />);
  const restart = screen.getByRole("button", { name: "重启并应用" });
  expect(screen.getByRole("heading", { name: "moc v0.3.0 已就绪" })).toBeTruthy();
  expect(restart.hasAttribute("disabled")).toBe(true);
  act(() => useUpdates.setState({ status }));
  fireEvent.click(restart);
  expect(fetchMock).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "确认关闭并重启" }));
  await waitFor(() => expect(useUpdates.getState().status?.restarting).toBe(true));
  expect(fetchMock).toHaveBeenCalledWith(
    "/updates",
    expect.objectContaining({
      body: JSON.stringify({ action: "restart", target: offer.target, jobs: 2, terminals: 1 }),
    }),
  );
});
