import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { StrictMode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { t } from "@/lib/i18n";
import * as api from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import type { ShellReport } from "@/protocol/types";
import { useConnection } from "@/store/connection";
import { invalidatePermissions } from "@/store/permissions";
import { useSessions } from "@/store/sessions";
import { checkShell, useShellCheck } from "@/store/shell-check";
import { useUi } from "@/store/ui";
import { DoctorDialog } from "./doctor-dialog";
import { ShellCheckDialog } from "./shell-check-dialog";

const report: ShellReport = {
  shell: "Git Bash",
  status: "incompatible_msys",
  path: "C:\\Git\\bin\\bash.exe",
  runtime_version: "3.3.6",
  detail: "NtCreateDirectoryObject: 0xC0000022",
  show_prompt: true,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useShellCheck.setState({ report: null });
  useSessions.setState({ draftSession: null });
  useConnection.setState({ status: "offline" });
  useUi.setState({ settings: { open: false }, doctor: false });
});

it("仅提示一次，保留诊断；保存设置后重新检测但不替用户切换权限", async () => {
  const call = vi
    .spyOn(rpc, "call")
    .mockResolvedValueOnce({ report })
    .mockResolvedValue({
      report: { ...report, show_prompt: false },
    });
  useConnection.setState({ status: "online" });
  useSessions.setState({
    draftSession: {
      cwd: "C:\\project",
      permission: "workspace",
      engine: "standard",
      autonomy: "default",
      plan: false,
      fast: false,
    },
  });
  const view = render(
    <StrictMode>
      <ShellCheckDialog />
    </StrictMode>,
  );
  await view.findByRole("dialog");
  expect(call).toHaveBeenCalledTimes(1);
  expect(view.getByRole("link").getAttribute("href")).toContain("git-for-windows/git-snapshots");
  expect(view.getByText(report.detail ?? "").closest("details")?.open).toBe(false);
  fireEvent.click(view.getByText(t("shellCheck.later")));
  expect(useShellCheck.getState().report?.detail).toBe(report.detail);
  act(() => invalidatePermissions());
  await waitFor(() => expect(call).toHaveBeenCalledTimes(2));
  expect(view.queryByRole("dialog")).toBeNull();
  act(() => useShellCheck.setState({ report }));
  fireEvent.click(await view.findByText(t("shellCheck.switch")));
  expect(useUi.getState().settings).toEqual({ open: true, section: "tools" });
  expect(useSessions.getState().draftSession?.permission).toBe("workspace");
});

it("关闭提示后仍可在诊断中下载兼容版本，换用兼容 Shell 后移除链接", async () => {
  vi.spyOn(api, "fetchDoctor").mockRejectedValue(new Error("offline"));
  const call = vi.spyOn(rpc, "call").mockResolvedValue({});
  call.mockResolvedValueOnce({ report: { ...report, show_prompt: false } });
  await checkShell("C:\\project", "full", false);
  expect(useShellCheck.getState().report?.show_prompt).toBe(false);
  useUi.setState({ doctor: true });
  const view = render(<DoctorDialog />);
  const link = await view.findByRole("link", { name: t("shellCheck.preview") });
  expect(link.getAttribute("href")).toContain("git-for-windows/git-snapshots");
  act(() => useShellCheck.setState({ report: { ...report, status: "ready", show_prompt: false } }));
  expect(view.queryByRole("link")).toBeNull();
});

it("切到 Full 后忽略旧工作区迟到的提示，不探测非 Windows 目录", async () => {
  const late = Promise.withResolvers<{ report: ShellReport }>();
  const call = vi.spyOn(rpc, "call").mockReturnValue(late.promise);
  const old = checkShell("C:\\project", "workspace_only");
  await checkShell("C:\\project", "full");
  late.resolve({ report });
  await old;
  await checkShell("/tmp", "workspace");
  expect(useShellCheck.getState().report).toBeNull();
  expect(call).toHaveBeenCalledTimes(1);
});
