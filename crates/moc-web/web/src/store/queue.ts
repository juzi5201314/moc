// 已确认的队列只在 Core 存在。这里合并轻量投影；本地副本只能由用户取回。
import { nanoid } from "nanoid";
import { toast } from "sonner";
import { create } from "zustand";
import { createIndexedDbDraftBackend, draftRevision, type QueueMarker } from "@/lib/draft-storage";
import { t } from "@/lib/i18n";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import type {
  InputPart,
  QueueAction,
  QueueCommand,
  QueuePrompt,
  QueueSnapshot,
  SessionQueueResult,
} from "@/protocol/types";
import { type Draft, type PendingItem, toInput, useComposer } from "./composer";
import { initComposerPersistence } from "./composer-persist";
import { useConnection } from "./connection";
import { isSessionSyncing } from "./subscriptions";
import { requestThreadFollow } from "./thread-scroll";
import { useTranscript } from "./transcript";

type View = { queue?: QueueSnapshot; saving?: boolean; unknown?: boolean };
export const useQueue = create<Record<string, View>>(() => ({}));
const patch = (sid: string, change: View) =>
  useQueue.setState((state) => ({ [sid]: { ...state[sid], ...change } }));
const scope = () => globalThis.location?.origin ?? "local";
const journal = createIndexedDbDraftBackend();
const active = new Set<string>();
const generations = new Map<string, number>();

// 补充应用事件可能早于 RPC 回执。只在本端仍有对应在途请求时短暂缓存。
const applied = new Map<string, Set<number>>();
export function steeringApplied(sid: string, target: string | null | undefined, id: number) {
  const composer = useComposer.getState();
  const pending = composer.pending[sid]?.filter(
    (p) => p.kind === "steer" && p.targetOperationId === target,
  );
  const item = pending?.find((p) => p.steerId === id);
  if (item) composer.removePending(sid, item.key);
  else if (target && pending?.some((p) => p.steerId === undefined)) {
    const ids = applied.get(target) ?? new Set<number>();
    ids.add(id);
    applied.set(target, ids);
  }
}
export function steeringAccepted(sid: string, item: PendingItem, id: number) {
  const composer = useComposer.getState();
  const target = item.targetOperationId;
  if (target && applied.get(target)?.delete(id)) composer.removePending(sid, item.key);
  else composer.updatePending(sid, item.key, { steerId: id });
  if (
    target &&
    !useComposer
      .getState()
      .pending[sid]?.some(
        (p) => p.kind === "steer" && p.targetOperationId === target && p.steerId === undefined,
      )
  )
    applied.delete(target);
}

function call(session_id: string, command: QueueCommand) {
  return rpc.call<SessionQueueResult>("session/queue", { session_id, command });
}

function empty(draft?: Draft) {
  return (
    !draft || (!draft.text && !draft.images.length && !draft.files.length && !draft.pastes?.length)
  );
}

/** 保存附件在原提示中的位置；文本被编辑后按原片段长度切分，不降级为命令。 */
export function draftFromPrompt(prompt: QueuePrompt): Draft {
  const order: Array<string | number> = [];
  const draft: Draft = {
    text: "",
    images: [],
    files: [],
    prompt: { mode: prompt.mode ?? undefined, order },
  };
  for (const part of prompt.input) {
    if (part.type === "text") {
      draft.text += part.text;
      order.push(part.text.length);
    } else {
      const id = nanoid();
      order.push(id);
      if (part.type === "file") draft.files.push({ id, path: part.path, name: part.name, size: 0 });
      else
        draft.images.push({
          id,
          number: part.number ?? undefined,
          name: `#${part.number ?? draft.images.length + 1}`,
          source: part.source,
          detail: part.detail ?? undefined,
        });
    }
  }
  return draft;
}

export function promptParts(draft: Draft, text: string): InputPart[] {
  if (!draft.prompt) return toInput(text, draft.images, draft.files);
  const order = draft.prompt.order;
  const parts = toInput(text, draft.images, draft.files);
  const full = parts[0]?.type === "text" ? parts[0].text : "";
  if (parts[0]?.type === "text") parts.shift();
  const ids = [...draft.images, ...draft.files.filter((f) => f.path)];
  const refs = new Map(ids.map(({ id }, i) => [id, parts[i]]));
  const result: InputPart[] = [];
  let offset = 0;
  let segments = order.filter((v) => typeof v === "number").length;
  if (!segments && full) result.push({ type: "text", text: full });
  for (const item of order) {
    if (typeof item === "string") {
      const part = refs.get(item);
      if (part) result.push(part);
      refs.delete(item);
    } else {
      const end = --segments ? offset + item : full.length;
      result.push({ type: "text", text: full.slice(offset, end) });
      offset = end;
    }
  }
  return result.concat([...refs.values()]);
}

export function supported(sid: string): boolean {
  if (!useConnection.getState().server?.capabilities?.session_queue) {
    toast.error(t("q.unsupported"));
    return false;
  }
  if (
    isSessionSyncing(sid) ||
    useConnection.getState().status !== "online" ||
    useTranscript.getState().bySession[sid]?.readOnly
  ) {
    toast.error(t("q.unsynced"));
    return false;
  }
  return true;
}

function install(sid: string, queue: QueueSnapshot, previews?: string[]) {
  if ((useQueue.getState()[sid]?.queue?.version ?? -1) > queue.version) return;
  patch(sid, { queue });
  const prev = useComposer.getState().pending[sid] ?? [];
  const byKey = new Map(prev.map((item) => [item.key, item]));
  const rows: PendingItem[] = queue.items.map((item, i) => ({
    key: item.item_id,
    kind: "queue",
    mode: item.mode ?? undefined,
    locked: queue.submitting === item.item_id,
    shell: item.shell,
    text: item.shell ? "! Shell" : (previews?.[i] ?? byKey.get(item.item_id)?.text ?? "…"),
    images: [],
    files: [],
  }));
  const local = prev.filter((item) => item.kind === "steer" || item.local);
  if (rows.length || prev.length)
    useComposer.setState((s) => ({ pending: { ...s.pending, [sid]: [...local, ...rows] } }));
}

async function refresh(sid: string) {
  const generation = generations.get(sid);
  try {
    const res = await call(sid, { type: "list" });
    if (generation === generations.get(sid)) install(sid, res.queue, res.previews);
  } catch (error) {
    if (useConnection.getState().status === "online") toast.error(String(error));
  }
}

export function queueChanged(sid: string, queue: QueueSnapshot) {
  if (!useQueue.getState()[sid]?.queue) return;
  if (useTranscript.getState().bySession[sid]?.readOnly) return;
  const old = useQueue.getState()[sid]?.queue;
  install(sid, queue);
  if (queue.items.some((item) => !old?.items.some((prev) => prev.item_id === item.item_id)))
    void refresh(sid);
}

export function attachQueue(sid: string, queue?: QueueSnapshot | null) {
  generations.set(sid, (generations.get(sid) ?? 0) + 1);
  patch(sid, { queue: undefined, unknown: false });
  if (!queue) {
    install(sid, { version: 0, items: [] });
    patch(sid, { queue: undefined });
    return;
  }
  install(sid, queue);
  if (queue.items.length) void refresh(sid);
  void reconcile(sid).catch(() => toast.error(t("q.unknown")));
}

function separate(marker: QueueMarker, unknown: boolean) {
  const { sessionId: sid, draft, requestId: key } = marker;
  const composer = useComposer.getState();
  if (!draft) return;
  if (composer.pending[sid]?.some((p) => p.key === key)) {
    composer.updatePending(sid, key, { local: unknown ? "unknown" : "draft" });
    return;
  }
  composer.pushPending(sid, {
    ...draft,
    key,
    kind: "queue",
    mode: draft.prompt?.mode,
    local: unknown ? "unknown" : "draft",
    recovered: draft,
  });
}

async function settle(marker: QueueMarker, recover: boolean) {
  if (!journal) return;
  const { sessionId: sid, draft, requestId } = marker;
  const composer = useComposer.getState();
  const result = await journal.settle(marker, recover, empty(composer.drafts[sid]));
  if (result === "separate") {
    separate(marker, false);
    return;
  }
  composer.removePending(sid, requestId);
  if (result === "installed" && draft) {
    if (empty(useComposer.getState().drafts[sid]))
      initComposerPersistence()?.replaceLocal(sid, draft);
    else {
      await journal.stage({ ...marker, revision: draftRevision(draft), recovered: true });
      separate(marker, false);
    }
  }
}

async function verify(marker: QueueMarker) {
  const { sessionId: sid, requestId } = marker;
  const result = await call(sid, { type: "receipt", request_id: requestId }).catch(() => null);
  if (result?.receipt?.request_id === requestId) await settle(marker, marker.action === "edit");
  else {
    separate(marker, true);
    patch(sid, { unknown: true });
  }
}

async function reconcile(sid: string) {
  if (!journal) return;
  await initComposerPersistence()?.ready;
  const generation = generations.get(sid);
  const markers = await journal.markers(scope(), sid);
  for (const marker of markers) {
    if (generation !== generations.get(sid)) return;
    if (active.has(marker.requestId)) continue;
    if (marker.recovered) separate(marker, false);
    else await verify(marker);
  }
}

type Submit = { source?: Draft; draft?: Draft; edit?: boolean };
async function write(sid: string, action: QueueAction, { source, draft, edit }: Submit = {}) {
  if (!supported(sid)) return false;
  const controller = initComposerPersistence();
  if (!journal || !controller) {
    toast.error(t("cb.draft_save_failed"));
    return false;
  }
  const view = useQueue.getState()[sid];
  if (view?.saving || !view?.queue) {
    toast(t("q.unsynced"));
    return false;
  }
  const expected_version = view.queue.version;
  const generation = generations.get(sid);
  const requestId = nanoid();
  const marker: QueueMarker = {
    sessionId: sid,
    requestId,
    scope: scope(),
    action: edit ? "edit" : action.type,
    draft,
    revision: source && draftRevision(source),
  };
  active.add(requestId);
  patch(sid, { saving: true });
  try {
    await controller.stage(sid, source, (previousRevision) =>
      journal.stage({ ...marker, previousRevision }),
    );
    if (source && useComposer.getState().drafts[sid] === source)
      controller.replaceLocal(sid, { text: "", images: [], files: [] });
    if (generation !== generations.get(sid) || !supported(sid)) {
      await settle(marker, Boolean(draft && !edit));
      return "retained";
    }
    // 直接排队或中断带有源草稿；补充被拒后自动转排队不能再次拉走阅读位置。
    if (source || action.type === "send_now") requestThreadFollow(sid);
    try {
      const result = await call(sid, {
        type: "write",
        request_id: requestId,
        expected_version,
        action,
      });
      if (result.receipt?.request_id !== requestId) {
        await verify(marker);
        return "retained";
      }
      if (generation === generations.get(sid)) queueChanged(sid, result.queue);
      await settle(marker, Boolean(edit));
      return true;
    } catch (error) {
      if (
        error instanceof RpcError &&
        error.code !== ErrorCode.ConnectionClosed &&
        error.code !== ErrorCode.InternalError
      ) {
        await settle(marker, Boolean(draft && !edit));
        toast.error(error.message);
        void refresh(sid);
      } else {
        await verify(marker);
      }
      return "retained";
    }
  } catch {
    toast.error(t("cb.draft_save_failed"));
    return false;
  } finally {
    active.delete(requestId);
    patch(sid, { saving: false });
  }
}

export function enqueue(
  sid: string,
  target: string | null | undefined,
  prompt: QueuePrompt,
  source?: Draft,
  interrupt = false,
) {
  if (!target) {
    toast(t("q.unsynced"));
    return Promise.resolve(false);
  }
  return write(
    sid,
    { type: interrupt ? "interrupt" : "enqueue", target_operation_id: target, prompt },
    { source, draft: draftFromPrompt(prompt) },
  );
}

export async function manage(
  sid: string,
  item: PendingItem,
  action: "edit" | "remove" | "send_now",
) {
  if (item.locked || (!item.local && !supported(sid))) return;
  const composer = useComposer.getState();
  if (action === "edit" && !empty(composer.drafts[sid])) {
    toast(t("q.nonempty"));
    return;
  }
  if (item.local) {
    const marker = (await journal?.markers(scope(), sid))?.find((m) => m.requestId === item.key);
    if (marker) {
      await settle(marker, action === "edit");
      patch(sid, {
        unknown: useComposer.getState().pending[sid]?.some((p) => p.local === "unknown"),
      });
    } else {
      if (action === "edit" && !empty(useComposer.getState().drafts[sid])) return;
      if (action === "edit" && item.recovered) composer.restore(sid, item.recovered);
      composer.removePending(sid, item.key);
    }
    return;
  }
  if (action === "send_now") {
    const view = useTranscript.getState().bySession[sid];
    const target = view?.mainOperationId ?? view?.activeOperationId;
    if (view?.running && !target) {
      toast(t("q.unsynced"));
      return;
    }
    await write(sid, { type: action, item_id: item.key, target_operation_id: target });
  } else if (action === "remove") await write(sid, { type: action, item_id: item.key });
  else {
    try {
      const version = useQueue.getState()[sid]?.queue?.version;
      const result = await call(sid, { type: "get", item_id: item.key });
      if (
        !result.prompt ||
        result.queue.version !== useQueue.getState()[sid]?.queue?.version ||
        result.queue.version !== version ||
        !empty(useComposer.getState().drafts[sid])
      ) {
        toast(t("q.unsynced"));
        return;
      }
      const draft = draftFromPrompt(result.prompt);
      if (
        draft.files.some((f) => !f.path) ||
        promptParts(draft, draft.text).length !== result.prompt.input.length
      ) {
        toast.error(t("q.invalid"));
        return;
      }
      await write(sid, { type: "remove", item_id: item.key }, { edit: true, draft });
    } catch (error) {
      toast.error(String(error));
    }
  }
}

export function move(sid: string, key: string, toIndex: number) {
  const all = useComposer.getState().pending[sid] ?? [];
  const target = all[toIndex];
  if (!target || target.local || target.kind !== "queue") return;
  const before = all
    .filter((i) => i.key !== key)
    .slice(toIndex)
    .find((p) => p.kind === "queue" && !p.local)?.key;
  void write(sid, { type: "move", item_id: key, before });
}
