// 产品更新属于 moc web 进程，不随会话或弹窗生命周期结束。每个标签页只维护一条只读订阅。
import { toast } from "sonner";
import { create } from "zustand";
import { t } from "@/lib/i18n";
import { authedUrl, clientListeners, wsUrl } from "@/protocol/client";
import { initComposerPersistence } from "./composer-persist";
import { hasFileEdits, useFiles } from "./files";
import { rememberUpdateSession } from "./tabs";

export type UpdateStatus = {
  phase:
    | "unavailable"
    | "idle"
    | "checking"
    | "available"
    | "downloading"
    | "verifying"
    | "installing"
    | "ready"
    | "failed";
  current: string;
  autoCheck: boolean;
  target: string | null;
  total: number | null;
  downloaded: number;
  bytesPerSecond: number;
  error: string | null;
  active: number;
  terminals: number;
  jobs: number;
  restarting: boolean;
};

type Action =
  | { action: "check" }
  | { action: "auto_check"; enabled: boolean }
  | { action: "install"; target: string }
  | { action: "restart"; target: string; terminals: number; jobs: number };

type ReleaseNote = { tag: string; body: string };

type UpdateStore = {
  status: UpdateStatus | null;
  connected: boolean;
  open: boolean;
  pending: Action["action"] | null;
  failure: string | null;
  setOpen: (open: boolean) => void;
  act: (request: Action) => Promise<void>;
};

export const useUpdates = create<UpdateStore>()((set, get) => ({
  status: null,
  connected: false,
  open: false,
  pending: null,
  failure: null,
  setOpen: (open) => set({ open, failure: null }),
  act: async (request) => {
    if (get().pending || !get().connected) return;
    set({ pending: request.action, failure: null });
    try {
      const response = await fetch(authedUrl("/updates"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(request),
      });
      if (!response.ok) throw new Error(t(response.status === 409 ? "up.changed" : "up.error"));
      if (request.action === "restart") {
        const { status } = get();
        if (status?.target === request.target) set({ status: { ...status, restarting: true } });
      }
    } catch (error) {
      const failure = error instanceof Error ? error.message : t("up.error");
      if (get().open) set({ failure });
      else toast.error(failure);
    } finally {
      set({ pending: null });
    }
  },
}));

export async function fetchReleaseNotes(signal: AbortSignal): Promise<ReleaseNote[]> {
  const response = await fetch(authedUrl("/updates/notes"), { signal });
  if (!response.ok) throw new Error(t("up.notes_error"));
  return response.json();
}

export function updatePercent(status: UpdateStatus) {
  return status.total ? Math.min(100, Math.floor((status.downloaded / status.total) * 100)) : null;
}

export function versionTag(version: string) {
  return version.startsWith("v") ? version : `v${version}`;
}

export function updateLabel(status: UpdateStatus) {
  const percent = updatePercent(status);
  if (status.restarting) return t("up.restarting");
  switch (status.phase) {
    case "downloading":
      return percent === null ? t("up.downloading") : `${t("up.downloading")} ${percent}%`;
    case "verifying":
      return t("up.verifying");
    case "installing":
      return t("up.installing");
    case "failed":
      return t("up.failed");
    case "ready":
      return t(status.active ? "up.waiting" : "up.restart");
    default:
      return status.target ? t("up.available", { tag: versionTag(status.target) }) : null;
  }
}

async function reloadAfterUpdate() {
  useUpdates.getState().setOpen(false);
  try {
    await initComposerPersistence()?.flush();
    if (!Object.values(useFiles.getState().bySession).some(({ tabs }) => tabs.some(hasFileEdits))) {
      rememberUpdateSession();
      window.location.reload();
      return;
    }
  } catch {
    // 浏览器拒绝保存草稿或本页会话时，不强制刷新。
  }
  toast.info(t("up.save_reload"), { duration: Number.POSITIVE_INFINITY });
}
export function connectUpdates() {
  let stopped = false;
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout>;
  let delay = 500;
  const connect = () => {
    socket = new WebSocket(wsUrl("/updates/ws"));
    socket.onmessage = (event) => {
      if (stopped) return;
      delay = 500;
      const status: UpdateStatus = JSON.parse(event.data);
      const previous = useUpdates.getState().status;
      useUpdates.setState({ status, connected: true });
      // 不能只等协议握手：升级后新 Core 可能已经不兼容当前页面的协议。
      if (previous?.phase === "ready" && previous.current !== status.current) {
        void reloadAfterUpdate();
      }
    };
    socket.onclose = () => {
      if (stopped) return;
      useUpdates.setState({ connected: false });
      retry = setTimeout(connect, delay);
      delay = Math.min(delay * 2, 5000);
    };
  };
  const start = () => {
    clientListeners.ready.delete(start);
    connect();
  };
  clientListeners.ready.add(start);
  return () => {
    stopped = true;
    clearTimeout(retry);
    clientListeners.ready.delete(start);
    socket?.close();
  };
}
