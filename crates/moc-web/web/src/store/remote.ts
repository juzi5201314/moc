// 订阅只同步公开状态。配对链接只在发起操作的标签页内存中保留，不进浏览器存储。
import { create } from "zustand";
import { isRemote } from "@/lib/remote-entry";
import { authedUrl } from "@/protocol/client";
import { subscribeStatus } from "@/protocol/status-stream";

type Failure =
  | "invalid"
  | "busy"
  | "missing"
  | "domain"
  | "token"
  | "port"
  | "origin"
  | "disconnected"
  | "storage"
  | "locked"
  | "limit"
  | "network";

export type RemoteStatus = {
  platform: string;
  installed: boolean | null;
  phase: "stopped" | "starting" | "running" | "stopping";
  id: number | null;
  standard: boolean;
  url: string | null;
  profile: { domain: string; port: number; saved: boolean } | null;
  ticket: string | null;
  devices: { id: string; last_used: number; remembered: boolean }[];
  error: Failure | null;
};

type Action =
  | { action: "inspect" | "start_quick" | "forget" }
  | { action: "start_standard"; domain: string; port: number; token?: string; remember: boolean }
  | { action: "stop"; id: number }
  | { action: "pair"; id: number; remember: boolean }
  | { action: "revoke"; device: string | null };

type Pairing = { id: string; link: string; expires: number };
type Reply = { started: number | null; pairing: Pairing | null };

type RemoteStore = {
  open: boolean;
  connected: boolean;
  status: RemoteStatus | null;
  pending: Action["action"] | null;
  failure: Failure | null;
  started: number | null;
  pairing: Pairing | null;
  rememberDevice: boolean;
  setOpen: (open: boolean) => void;
  act: (request: Action) => Promise<void>;
};

export const useRemote = create<RemoteStore>()((set, get) => ({
  open: false,
  connected: false,
  status: null,
  pending: null,
  failure: null,
  started: null,
  pairing: null,
  rememberDevice: true,
  setOpen(open) {
    if (isRemote) return;
    set({ open, failure: null });
    if (open) void get().act({ action: "inspect" });
  },
  async act(request) {
    if (isRemote || get().pending || !get().connected) return;
    set({ pending: request.action, failure: null });
    try {
      const response = await fetch(authedUrl("/remote"), {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(request),
        redirect: "error",
        signal: AbortSignal.timeout(10_000),
      });
      if (!response.ok) {
        set({ failure: await response.json() });
        return;
      }
      const reply: Reply = await response.json();
      if (reply.started !== null) set({ started: reply.started });
      if (request.action === "pair") {
        set({ pairing: reply.pairing, rememberDevice: request.remember });
      }
    } catch {
      set({ failure: "network" });
    } finally {
      set({ pending: null });
      pairOnStart();
    }
  },
}));

// 启动回执和 WebSocket 就绪通知的顺序不固定，只有发起 Start 的页面自动申请一次票据。
function pairOnStart() {
  const { started, status, pending, connected, rememberDevice, act } = useRemote.getState();
  if (!connected || pending || !status || started === null || status.id !== started) return;
  if (status.phase !== "running") return;
  useRemote.setState({ started: null });
  void act({ action: "pair", id: started, remember: rememberDevice });
}

export function connectRemote() {
  if (isRemote) return;
  return subscribeStatus<RemoteStatus>(
    "/remote/ws",
    (status) => {
      const { connected, pairing, open, act } = useRemote.getState();
      useRemote.setState({
        status,
        connected: true,
        pairing: status.ticket === pairing?.id ? pairing : null,
      });
      if (!connected && open) void act({ action: "inspect" });
      pairOnStart();
    },
    () => useRemote.setState({ connected: false }),
  );
}
