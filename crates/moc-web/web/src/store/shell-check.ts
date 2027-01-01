import { useEffect } from "react";
import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type { SessionPermission, ShellCheckResult, ShellReport } from "@/protocol/types";
import { useConnection } from "./connection";
import { usePermissions } from "./permissions";
import { useSessions } from "./sessions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";
import { useUi } from "./ui";

// 固定到已验证过工作区隔离、子进程和管道的上游快照。
export const testedGitRelease =
  "https://github.com/git-for-windows/git-snapshots/releases/tag/prerelease-2.98.0-rc2.windows.1-8-gbc7d710cfd-20261217105111";
export const useShellCheck = create<{ report: ShellReport | null }>(() => ({ report: null }));

export function dismissShellPrompt() {
  useShellCheck.setState(({ report }) => ({ report: report && { ...report, show_prompt: false } }));
}

let pending: Promise<ShellCheckResult> | undefined;

export async function checkShell(
  cwd?: string,
  mode?: SessionPermission,
  notify = true,
  refresh = false,
) {
  pending = undefined;
  useShellCheck.setState({ report: null });
  // 远程浏览器与运行 Shell 的主机可能使用不同平台。
  if (
    !cwd ||
    !/^(?:[a-z]:[\\/]|\\\\)/i.test(cwd) ||
    (notify && mode && mode !== "workspace" && mode !== "workspace_only")
  )
    return;
  const request = rpc.call<ShellCheckResult>("config/check_shell", { cwd, mode, notify, refresh });
  pending = request;
  const result = await request.catch(() => undefined);
  if (pending === request) {
    pending = undefined;
    useShellCheck.setState({ report: result?.report ?? null });
  }
}

export function useShellCheckSync() {
  const active = useTabs((state) => state.active) ?? "draft-session";
  const session = useTranscript((state) => state.metaBySession[active]?.info);
  const draft = useSessions((state) => state.draftSession);
  const online = useConnection((state) => state.status === "online");
  const home = useConnection((state) => state.config?.cwd);
  const isDraft = active === "draft-session";
  const cwd = isDraft ? (draft?.cwd ?? home) : session?.cwd;
  const mode = isDraft ? draft?.permission : session?.permission;
  const epoch = usePermissions((state) => state.epoch);
  const doctor = useUi((state) => state.doctor);
  const settings = useUi((state) => state.settings.open);
  useEffect(() => {
    // 设置保存期间只刷新诊断，关闭设置后再领取提醒，避免卸载或切换页面丢失提示。
    const timer = window.setTimeout(() => {
      if (epoch === usePermissions.getState().epoch)
        void checkShell(online ? cwd : undefined, mode, !doctor && !settings, doctor);
    }, 0);
    return () => window.clearTimeout(timer);
  }, [online, cwd, mode, epoch, doctor, settings]);
}
