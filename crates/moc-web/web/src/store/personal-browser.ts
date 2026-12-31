// 本标签独有的控制连接和临时附件。不要接入草稿、广播、历史或持久化中间件。
import { nanoid } from "nanoid";
import { toast } from "sonner";
import { create } from "zustand";
import { t } from "@/lib/i18n";
import { wsUrl } from "@/protocol/client";

export type Candidate = { id: string; title: string; url: string };
export type LocalItem = { id: string; ref?: string; name?: string; role?: string; image?: string };
type Source = { title: string; write: boolean };
type Personal = {
  source?: Source;
  stream?: MediaStream;
  dialog?: "choose" | "manage" | "preview";
  tabs?: Candidate[];
  error?: boolean;
  round?: string;
  items: LocalItem[];
  sending?: boolean;
};
const empty: Personal = { items: [] };
const store = create<Record<string, Personal>>(() => ({}));
export function usePersonal(key: string) {
  return store((s) => s[key] ?? empty);
}
export function personal(key: string) {
  return store.getState()[key] ?? empty;
}
export function patchPersonal(key: string, patch: Partial<Personal>) {
  store.setState({ [key]: { ...personal(key), ...patch } });
}
const controls = new Map<string, WebSocket>();
const pending = new Map<string, { id: string; resolve: (valid: boolean) => void }>();
const sharing = new Map<string, symbol>();
export function attachLocal(key: string, items: Omit<LocalItem, "id">[]) {
  const next = [...personal(key).items, ...items.map((item) => ({ ...item, id: nanoid() }))];
  if (next.reduce((sum, i) => sum + (i.image?.length ?? 0), 0) > 16 * 1024 * 1024) {
    toast.error(t("personal.large"));
    return;
  }
  patchPersonal(key, { items: next });
}
export function stopDisplay(key: string) {
  sharing.delete(key);
  const { stream } = personal(key);
  if (!stream) return;
  patchPersonal(key, { stream: undefined, dialog: undefined });
  for (const track of stream.getTracks()) track.stop();
}
export function disconnect(key: string) {
  const ws = controls.get(key);
  controls.delete(key);
  ws?.close();
  pending.get(key)?.resolve(false);
  pending.delete(key);
  patchPersonal(key, {
    source: undefined,
    tabs: undefined,
    round: undefined,
    dialog: undefined,
    items: personal(key).items.filter((i) => !i.ref),
  });
}
export function discardPersonal(key: string) {
  if (!store.getState()[key]) return;
  stopDisplay(key);
  disconnect(key);
  const next = { ...store.getState() };
  delete next[key];
  store.setState(next, true);
}
function replace(key: string) {
  const s = personal(key);
  if ((s.source || s.stream) && !window.confirm(t("personal.replace"))) return false;
  stopDisplay(key);
  disconnect(key);
  return true;
}
export async function shareDisplay(key: string) {
  if (!window.isSecureContext || !navigator.mediaDevices?.getDisplayMedia) {
    toast.error(t("personal.insecure"));
    return;
  }
  if (!replace(key)) return;
  const request = Symbol();
  sharing.set(key, request);
  try {
    // 不经菜单退场、权限预检或异步调度，保留当前用户激活。
    const stream = await navigator.mediaDevices.getDisplayMedia({ video: true, audio: false });
    const track = stream.getVideoTracks()[0];
    if (sharing.get(key) !== request || !track || track.readyState === "ended") {
      for (const t of stream.getTracks()) t.stop();
      return;
    }
    track.addEventListener(
      "ended",
      () => {
        if (personal(key).stream === stream) {
          stopDisplay(key);
          toast(t("personal.stopped"));
        }
      },
      { once: true },
    );
    patchPersonal(key, { stream, dialog: "preview" });
  } catch {
    if (sharing.get(key) === request) toast(t("personal.denied"));
  }
}
export function control(key: string, msg: Record<string, unknown>) {
  const ws = controls.get(key);
  if (ws?.readyState !== WebSocket.OPEN) {
    toast.error(t("personal.lost"));
    return false;
  }
  ws.send(JSON.stringify(msg));
  return true;
}
export async function validateLocal(key: string, items: LocalItem[]) {
  const refs = items.flatMap((i) => (i.ref ? [i.ref] : []));
  if (!refs.length) return true;
  const id = nanoid();
  return new Promise<boolean>((resolve) => {
    const timer = setTimeout(() => {
      pending.delete(key);
      resolve(false);
    }, 5000);
    pending.set(key, {
      id,
      resolve: (ok) => {
        clearTimeout(timer);
        resolve(ok);
      },
    });
    if (!control(key, { type: "validate", id, refs })) {
      pending.get(key)?.resolve(false);
      pending.delete(key);
    }
  });
}
export function listTabs(key: string) {
  if (!replace(key)) return;
  patchPersonal(key, { dialog: "choose", error: key === "draft-session" });
  if (key === "draft-session") return;
  const ws = new WebSocket(wsUrl(`/browser/${encodeURIComponent(key)}/personal`));
  controls.set(key, ws);
  ws.onopen = () => {
    if (controls.get(key) === ws) control(key, { type: "list" });
  };
  ws.onclose = () => {
    if (controls.get(key) !== ws) return;
    const choosing = personal(key).dialog === "choose";
    disconnect(key);
    if (choosing) patchPersonal(key, { dialog: "choose", error: true });
    else toast(t("personal.lost"));
  };
  ws.onmessage = (e) => {
    if (controls.get(key) !== ws) return;
    const v = JSON.parse(e.data),
      s = personal(key);
    switch (v.type) {
      case "tabs":
        patchPersonal(key, { tabs: v.tabs });
        break;
      case "source":
        patchPersonal(key, {
          source: { title: v.title, write: v.write },
          tabs: undefined,
          dialog: undefined,
        });
        break;
      case "ended":
        disconnect(key);
        toast(t("personal.lost"));
        break;
      case "picking":
        patchPersonal(key, { round: v.round, dialog: undefined });
        toast(t("personal.switch"));
        break;
      case "picked":
        if (s.round && s.round === v.round) {
          patchPersonal(key, { round: undefined });
          attachLocal(key, v.items);
        }
        break;
      case "unsupported":
        if (s.round === v.round) {
          patchPersonal(key, { round: undefined });
          toast.error(t("personal.failed"));
        }
        break;
      case "capture":
        patchPersonal(key, { dialog: undefined });
        attachLocal(key, [{ image: v.image }]);
        break;
      case "valid":
        if (pending.get(key)?.id === v.id) {
          pending.get(key)?.resolve(true);
          pending.delete(key);
        }
        break;
      default:
        pending.get(key)?.resolve(false);
        pending.delete(key);
        if (s.dialog === "choose") patchPersonal(key, { error: true, tabs: undefined });
        else toast.error(t("personal.failed"));
    }
  };
}
if (typeof window !== "undefined")
  window.addEventListener("pagehide", () => {
    for (const key of sharing.keys()) stopDisplay(key);
    for (const key of controls.keys()) disconnect(key);
    store.setState({}, true);
  });
