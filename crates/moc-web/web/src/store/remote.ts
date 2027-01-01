// 订阅只同步状态和链接版本。私人链接仅在本机面板打开时读取，不进浏览器存储。
import { create } from "zustand";
import { isRemote } from "@/lib/remote-entry";
import { authedUrl } from "@/protocol/client";
import { subscribeStatus } from "@/protocol/status-stream";

type Failure =
  | "invalid"
  | "busy"
  | "bind"
  | "missing"
  | "domain"
  | "token"
  | "origin"
  | "disconnected"
  | "storage"
  | "locked"
  | "limit"
  | "network";

export type Device = { id: string; name: string; last_used: number; remembered: boolean };
export type Approval = { id: string; name: string; origin: string; code: string };
export type DirectStatus = {
  enabled: boolean;
  lan: boolean;
  listening_lan: boolean;
  address: string | null;
  manual: boolean;
  proxy: string | null;
  confirmed: boolean;
  ticket: string | null;
  devices: Device[];
  pending: Approval[];
  error: Failure | null;
};
type Route = { domain: string; auto_start: boolean };
export type RemoteStatus = {
  platform: string;
  installed: boolean | null;
  phase: "stopped" | "starting" | "awaiting_route" | "verifying" | "running" | "stopping";
  id: number | null;
  standard: boolean;
  url: string | null;
  origin_url: string;
  profile: Route | null;
  route: Route | null;
  ticket: string | null;
  devices: Device[];
  pending: Approval[];
  direct: DirectStatus;
  error: Failure | null;
};

type Action =
  | { action: "inspect" | "start_quick" | "forget" }
  | { action: "start_standard"; token: string }
  | ({ action: "start_standard" } & Route)
  | ({ action: "verify_standard"; id: number } & Route)
  | { action: "stop"; id: number }
  | { action: "tunnel_decide"; id: string; allow: boolean }
  | { action: "pair"; id: number }
  | { action: "revoke"; device: string | null }
  | { action: "rename"; device: string; name: string };

type DirectAction =
  | { action: "direct_enable"; enabled: boolean }
  | { action: "direct_lan"; lan: boolean }
  | { action: "direct_address"; address: string | null; proxy: string | null }
  | { action: "direct_confirm"; address: string }
  | { action: "direct_link" }
  | { action: "direct_decide"; id: string; allow: boolean }
  | { action: "direct_revoke"; device: string | null }
  | { action: "direct_rename"; device: string; name: string };

type Pairing = { id: string; link: string; expires: number | null };
type Credentials = { id: string; token: string; link: string | null };
type Reply = { started: number | null; pairing: Pairing | null; direct: Credentials | null };
type Panel = { entry: "Direct" | "Cloudflare"; view: "scan" | "settings" };

function post(request: Action | DirectAction) {
  return fetch(authedUrl("/remote"), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(request),
    redirect: "error",
    signal: AbortSignal.timeout(10_000),
  });
}

type RemoteStore = {
  open: boolean;
  panel: Panel | null;
  togglePanel: (entry: Panel["entry"], view: Panel["view"]) => void;
  connected: boolean;
  status: RemoteStatus | null;
  pending: Action["action"] | null;
  failure: Failure | null;
  started: number | null;
  pairing: Pairing | null;
  directPending: DirectAction["action"] | null;
  directFailure: Failure | null;
  credentials: Credentials | null;
  directEpoch: number;
  directAct: (request: DirectAction) => Promise<void>;
  setOpen: (open: boolean) => void;
  act: (request: Action) => Promise<void>;
};

export const useRemote = create<RemoteStore>()((set, get) => ({
  open: false,
  panel: null,
  togglePanel(entry, view) {
    const { panel } = get();
    set({ panel: panel?.entry === entry && panel.view === view ? null : { entry, view } });
  },
  connected: false,
  status: null,
  pending: null,
  failure: null,
  started: null,
  pairing: null,
  directPending: null,
  directFailure: null,
  credentials: null,
  directEpoch: 0,
  async directAct(request) {
    const { connected, directPending, directEpoch, status } = get();
    if (isRemote || !connected || directPending) return;
    if (request.action === "direct_link" && !get().open) return;
    set({ directPending: request.action, directFailure: null });
    try {
      const response = await post(request);
      if (!response.ok) {
        set({ directFailure: await response.json() });
        return;
      }
      const reply: Reply = await response.json();
      const current = get();
      if (
        reply.direct &&
        current.connected &&
        current.open &&
        directEpoch === current.directEpoch &&
        reply.direct.id === current.status?.direct.ticket
      ) {
        set({ credentials: reply.direct });
      }
    } catch {
      set({ directFailure: "network" });
    } finally {
      set({ directPending: null });
      if (
        request.action !== "direct_link" ||
        directEpoch !== get().directEpoch ||
        status?.direct.ticket !== get().status?.direct.ticket
      )
        syncDirect();
    }
  },
  setOpen(open) {
    if (isRemote) return;
    set({ open, panel: null, failure: null, directFailure: null });
    if (open) syncDirect();
    else set({ credentials: null, directEpoch: get().directEpoch + 1 });
    if (!open && get().status?.standard) set({ pairing: null });
    if (open) void get().act({ action: "inspect" });
  },
  async act(request) {
    if (isRemote || get().pending || !get().connected) return;
    const previous = get().status;
    set({ pending: request.action, failure: null });
    try {
      const response = await post(request);
      if (!response.ok) {
        set({ failure: await response.json() });
        return;
      }
      const reply: Reply = await response.json();
      if (reply.started !== null) set({ started: reply.started });
      if (request.action === "pair") {
        const { status, open } = get();
        if (
          status?.id === request.id &&
          (!status.standard || (open && status.ticket === reply.pairing?.id))
        ) {
          set({ pairing: reply.pairing });
        }
      }
    } catch {
      set({ failure: "network" });
    } finally {
      set({ pending: null });
      // 读取链接期间，其他标签页可能已重置它。只在版本变化时再取一次。
      if (request.action !== "pair" || previous?.ticket !== get().status?.ticket) syncLink();
    }
  },
}));

export function decideApproval(direct: boolean, id: string, allow: boolean) {
  const { act, directAct } = useRemote.getState();
  return direct
    ? directAct({ action: "direct_decide", id, allow })
    : act({ action: "tunnel_decide", id, allow });
}

function syncDirect() {
  const { status, connected, open, credentials, directPending, directFailure, directAct } =
    useRemote.getState();
  const ticket = status?.direct.ticket;
  if (
    ticket &&
    connected &&
    open &&
    !directPending &&
    !directFailure &&
    credentials?.id !== ticket
  ) {
    void directAct({ action: "direct_link" });
  }
}
// Standard 在打开面板或链接重置时读取同一条链接。Quick 仅由发起启动的页面申请一次。
function syncLink() {
  const { started, status, open, pending, connected, pairing, failure, act } = useRemote.getState();
  if (!connected || pending || failure) return;
  if (status?.phase !== "running" || status.id === null) return;
  if (status.standard) {
    if (!open || !status.ticket || pairing?.id === status.ticket) return;
  } else if (started !== status.id) return;
  useRemote.setState({ started: null });
  void act({ action: "pair", id: status.id });
}

export function connectRemote() {
  if (isRemote) return;
  return subscribeStatus<RemoteStatus>(
    "/remote/ws",
    (status) => {
      const {
        connected,
        pairing,
        credentials,
        open,
        act,
        panel,
        status: previous,
      } = useRemote.getState();
      // 入口重启或地址变化后，不能沿用上一次展开的登录码。
      const sameEntry =
        panel?.entry === "Direct"
          ? status.direct.enabled &&
            (panel.view === "settings" || previous?.direct.ticket === status.direct.ticket)
          : previous?.id === status.id;
      useRemote.setState({
        status,
        panel: sameEntry ? panel : null,
        connected: true,
        pairing: status.ticket === pairing?.id ? pairing : null,
        credentials: status.direct.ticket === credentials?.id ? credentials : null,
      });
      if (!connected && open) void act({ action: "inspect" });
      syncDirect();
      syncLink();
    },
    () =>
      useRemote.setState((state) => ({
        connected: false,
        panel: null,
        credentials: null,
        directFailure: null,
        directEpoch: state.directEpoch + 1,
      })),
  );
}
