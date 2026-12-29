// 输入框草稿的持久化协调器：将 useComposer.drafts 与本地 IndexedDB、页面生命周期及跨标签页广播连接。
// 启动时仅加载轻量目录并按活跃会话/展开态 Ask 懒加载单条草稿，避免后台闲置附件占用首屏 I/O 与堆内存。
// 待发队列由 Core 管理，本地只保存不可自动派发的请求核对副本。

import { nanoid } from "nanoid";
import { toast } from "sonner";
import {
  createIndexedDbDraftBackend,
  DRAFT_SESSION_KEY,
  DraftStorage,
  draftRevision,
  isDraftLikelyEmpty,
  sanitizeDraftForStorage,
} from "@/lib/draft-storage";
import { t } from "@/lib/i18n";
import { useAsk } from "./ask";
import { askDraftKey, type Draft, useComposer } from "./composer";
import { draftBeforePreview } from "./input-history";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";

const CHANNEL_NAME = "moc-web-drafts";
/** 连续打字防抖与最长写入间隔：保证频繁输入不放大 I/O，同时崩溃/断电最多丢失约 1 秒内输入。 */
const TEXT_DEBOUNCE_MS = 300;
const TEXT_MAX_WAIT_MS = 1000;
/** 图片/文件/粘贴块/恢复等离散改动合并窗口：把同一操作触发的多次 store 写入合并为一次事务。 */
const DISCRETE_DEBOUNCE_MS = 50;
/** 长驻标签页切回前台时的过期清扫最小间隔（1 小时）。 */
const SWEEP_INTERVAL_MS = 60 * 60 * 1000;

export type DraftWarnKind = "files" | "attachments" | "quota";

type BroadcastMessage =
  | { type: "deleted"; keys: string[]; senderId: string }
  | { type: "staged"; key: string; revisions: string[]; senderId: string }
  | { type: "updated"; key: string; updatedAt: number; senderId: string };

type ChannelLike = {
  postMessage: (message: unknown) => void;
  addEventListener: (type: "message", listener: (event: MessageEvent) => void) => void;
  removeEventListener: (type: "message", listener: (event: MessageEvent) => void) => void;
  close?: () => void;
};

type PendingWrite = {
  draft: Draft;
  timer: ReturnType<typeof setTimeout>;
  firstAt: number;
  /** 仅当本防抖窗口内合并的全部改动都属于纯文本修改时为 true。 */
  textOnly: boolean;
};

export type ComposerPersistenceOptions = {
  storage: DraftStorage;
  channel?: ChannelLike | null;
  textDebounceMs?: number;
  textMaxWaitMs?: number;
  discreteDebounceMs?: number;
  sweepIntervalMs?: number;
  now?: () => number;
  getActiveKey?: () => string;
  getActiveAskKeys?: (sessionId: string) => readonly string[];
  getProtectedKeys?: () => ReadonlySet<string>;
  onWarn?: (kind: DraftWarnKind) => void;
  attachWindowEvents?: boolean;
};

export type ComposerPersistenceController = {
  ready: Promise<void>;
  hydrateKey: (key: string) => Promise<void>;
  flush: () => Promise<void>;
  stage: (
    key: string,
    source: Draft | undefined,
    write: (previousRevision?: string) => Promise<void>,
  ) => Promise<void>;
  replaceLocal: (key: string, draft: Draft) => void;
  sweepExpired: () => Promise<string[]>;
  pruneSessions: (liveSessionIds: ReadonlySet<string>) => Promise<string[]>;
  dispose: () => void;
};

function defaultWarn(kind: DraftWarnKind): void {
  if (kind === "files") toast.warning(t("cb.draft_degraded_files"));
  else if (kind === "attachments") toast.warning(t("cb.draft_degraded_attachments"));
  else toast.warning(t("cb.draft_save_failed"));
}

function defaultActiveKey(): string {
  return useTabs.getState().active ?? DRAFT_SESSION_KEY;
}

function defaultActiveAskKeys(sessionId: string): string[] {
  const activeAsk = useTranscript.getState().asks[sessionId]?.[0];
  if (!activeAsk) return [];
  const askState = useAsk.getState().byRequest[activeAsk.request_id];
  if (askState?.parked) return [];
  return activeAsk.questions.map((question) => askDraftKey(activeAsk.request_id, question.id));
}

function defaultProtectedKeys(): ReadonlySet<string> {
  const { active, open } = useTabs.getState();
  const keys = new Set<string>(open);
  if (active) keys.add(active);
  keys.add(DRAFT_SESSION_KEY);
  return keys;
}

function isTextOnlyEdit(prev: Draft | undefined, next: Draft): boolean {
  if (!prev) {
    return (
      next.images.length === 0 &&
      next.files.length === 0 &&
      (next.pastes?.length ?? 0) === 0 &&
      !next.prompt
    );
  }
  return (
    prev.images === next.images &&
    prev.files === next.files &&
    prev.pastes === next.pastes &&
    prev.prompt === next.prompt
  );
}

/** 创建可独立管理与测试的输入框草稿持久化控制器。 */
export function createComposerPersistence(
  options: ComposerPersistenceOptions,
): ComposerPersistenceController {
  const {
    storage,
    channel = null,
    textDebounceMs = TEXT_DEBOUNCE_MS,
    textMaxWaitMs = TEXT_MAX_WAIT_MS,
    discreteDebounceMs = DISCRETE_DEBOUNCE_MS,
    sweepIntervalMs = SWEEP_INTERVAL_MS,
    now = () => Date.now(),
    getActiveKey = defaultActiveKey,
    getActiveAskKeys = defaultActiveAskKeys,
    getProtectedKeys = defaultProtectedKeys,
    onWarn = defaultWarn,
    attachWindowEvents = true,
  } = options;

  const senderId = nanoid();
  const pendingWrites = new Map<string, PendingWrite>();
  const persisted = new Map<string, string>();
  const lastWarningByKey = new Map<string, DraftWarnKind>();
  /** 已尝试或完成按需恢复（或本地已编辑）的草稿键集合。 */
  const loadedKeys = new Set<string>();
  /** 正在进行中的单键恢复任务，防止重复并发读库。 */
  const inflightHydrations = new Map<string, Promise<void>>();
  /** 跨标签页收到更新但尚未加载到本页内存的键，后续切入时需触发 loadOne。 */
  const remoteUpdatedKeys = new Set<string>();
  /** 每个键的本地交互单调代际：异步恢复晚于本地输入/清空时绝不覆盖最新状态。 */
  const touchedVersions = new Map<string, number>();
  const inflightOps = new Set<Promise<unknown>>();

  let disposed = false;
  let catalogLoaded = false;
  let applyingExternal = false;
  let lastSweepAt = now();

  const track = <T>(promise: Promise<T>): Promise<T> => {
    inflightOps.add(promise);
    void promise.finally(() => inflightOps.delete(promise));
    return promise;
  };

  const broadcast = (message: BroadcastMessage): void => {
    if (!channel || disposed) return;
    try {
      channel.postMessage(message);
    } catch {
      // 频道已关闭或不可用时忽略。
    }
  };

  const warnOnce = (key: string, kind: DraftWarnKind): void => {
    if (lastWarningByKey.get(key) === kind) return;
    lastWarningByKey.set(key, kind);
    onWarn(kind);
  };

  const isCurrentlyActiveKey = (key: string): boolean => {
    const activeSession = getActiveKey();
    if (key === activeSession) return true;
    return getActiveAskKeys(activeSession).includes(key);
  };

  const applyExternalDraftPatch = (
    mutator: (drafts: Record<string, Draft>) => Record<string, Draft> | null,
  ): void => {
    const current = useComposer.getState().drafts;
    const next = mutator(current);
    if (!next) return;
    applyingExternal = true;
    try {
      useComposer.setState({ drafts: next });
    } finally {
      applyingExternal = false;
    }
  };

  const commitSave = (key: string, draft: Draft, textOnly: boolean): Promise<void> => {
    return track(
      storage.save(key, draft, { textOnly }).then((result) => {
        if (disposed) return;
        if (result.status === "saved" || result.status === "degraded")
          persisted.set(key, draftRevision(draft));
        if (result.status === "saved") {
          lastWarningByKey.delete(key);
          broadcast({ type: "updated", key, updatedAt: result.updatedAt, senderId });
        } else if (result.status === "degraded") {
          warnOnce(key, result.reason);
          broadcast({ type: "updated", key, updatedAt: result.updatedAt, senderId });
        } else if (result.status === "deleted") {
          lastWarningByKey.delete(key);
          broadcast({ type: "deleted", keys: [key], senderId });
        } else if (result.status === "failed" && result.reason === "quota") {
          warnOnce(key, "quota");
        }
      }),
    );
  };

  const scheduleSave = (key: string, draft: Draft, discrete: boolean): void => {
    const currentTime = now();
    const existing = pendingWrites.get(key);
    if (existing) clearTimeout(existing.timer);
    const firstAt = existing ? existing.firstAt : currentTime;
    const textOnly = existing ? existing.textOnly && !discrete : !discrete;
    const useDiscreteDelay = discrete || (existing !== undefined && !existing.textOnly);

    let delay: number;
    if (useDiscreteDelay) {
      delay = discreteDebounceMs;
    } else {
      const elapsed = Math.max(0, currentTime - firstAt);
      const remainingMaxWait = Math.max(0, textMaxWaitMs - elapsed);
      delay = Math.min(textDebounceMs, remainingMaxWait);
    }

    const timer = setTimeout(() => {
      const entry = pendingWrites.get(key);
      if (!entry) return;
      pendingWrites.delete(key);
      void commitSave(key, entry.draft, entry.textOnly);
    }, delay);

    pendingWrites.set(key, { draft, timer, firstAt, textOnly });
  };

  const cancelPending = (key: string): void => {
    const existing = pendingWrites.get(key);
    if (!existing) return;
    clearTimeout(existing.timer);
    pendingWrites.delete(key);
  };

  const flush = (): Promise<void> => {
    const tasks: Promise<void>[] = [];
    for (const [key, entry] of pendingWrites.entries()) {
      clearTimeout(entry.timer);
      pendingWrites.delete(key);
      tasks.push(commitSave(key, entry.draft, entry.textOnly));
    }
    return Promise.all([...tasks, ...inflightOps]).then(() => undefined);
  };

  /** 按单键懒加载草稿；若在异步读盘完成前用户已抢先输入或清空，晚到结果自动丢弃。 */
  const hydrateKey = (key: string): Promise<void> => {
    if (disposed || !key || loadedKeys.has(key)) return Promise.resolve();
    const existing = inflightHydrations.get(key);
    if (existing) return existing;

    if (catalogLoaded && !storage.hasInIndex(key) && !remoteUpdatedKeys.has(key)) {
      loadedKeys.add(key);
      return Promise.resolve();
    }

    remoteUpdatedKeys.delete(key);
    const versionAtStart = touchedVersions.get(key) ?? 0;
    const task = track(
      storage
        .loadOne(key)
        .then((record) => {
          if (disposed) return;
          if ((touchedVersions.get(key) ?? 0) !== versionAtStart || pendingWrites.has(key)) {
            loadedKeys.add(key);
            return;
          }
          loadedKeys.add(key);
          if (!record) return;
          applyExternalDraftPatch((current) => {
            if (!isDraftLikelyEmpty(draftBeforePreview(current[key]))) return null;
            persisted.set(key, draftRevision(record.draft));
            return { ...current, [key]: record.draft };
          });
        })
        .catch(() => undefined)
        .finally(() => {
          inflightHydrations.delete(key);
        }),
    );

    inflightHydrations.set(key, task);
    return task;
  };

  const hydrateSessionAndAsks = (sessionKey: string): Promise<void> => {
    const keys = [sessionKey, ...getActiveAskKeys(sessionKey)];
    return Promise.all(keys.map((key) => hydrateKey(key))).then(() => undefined);
  };

  // 按键热路径：基于轻量字段 O(1) 判断空草稿与变更键，避免每次按键同步执行正则与文件遍历。
  const unsubscribe = useComposer.subscribe((state, prev) => {
    if (disposed || applyingExternal || state.drafts === prev.drafts) return;

    const deletedKeys: string[] = [];

    for (const key in state.drafts) {
      if (state.drafts[key] === prev.drafts[key]) continue;
      // 仅翻阅历史不覆盖 IndexedDB 中的原草稿，也不向其他标签页广播。
      const nextDraft = draftBeforePreview(state.drafts[key]);
      const prevDraft = draftBeforePreview(prev.drafts[key]);
      if (nextDraft === prevDraft) continue;

      touchedVersions.set(key, (touchedVersions.get(key) ?? 0) + 1);
      loadedKeys.add(key);

      if (!nextDraft || isDraftLikelyEmpty(nextDraft)) {
        // 清空或删除草稿零防抖立刻删库，避免刚发送就刷新导致幽灵草稿复活。
        cancelPending(key);
        lastWarningByKey.delete(key);
        deletedKeys.push(key);
        continue;
      }

      const discrete = !isTextOnlyEdit(prevDraft, nextDraft);
      scheduleSave(key, nextDraft, discrete);
    }

    for (const key in prev.drafts) {
      if (key in state.drafts) continue;
      if (draftBeforePreview(prev.drafts[key]) === undefined) continue;
      touchedVersions.set(key, (touchedVersions.get(key) ?? 0) + 1);
      loadedKeys.add(key);
      cancelPending(key);
      lastWarningByKey.delete(key);
      deletedKeys.push(key);
    }

    if (deletedKeys.length > 0) {
      void track(
        storage.remove(deletedKeys).then(() => {
          if (!disposed) broadcast({ type: "deleted", keys: deletedKeys, senderId });
        }),
      );
    }
  });

  const unsubscribeTabs = useTabs.subscribe((state, prev) => {
    if (disposed || state.active === prev.active) return;
    void hydrateSessionAndAsks(state.active ?? DRAFT_SESSION_KEY);
  });

  const unsubscribeTranscript = useTranscript.subscribe((state, prev) => {
    if (disposed || state.asks === prev.asks) return;
    const activeSession = getActiveKey();
    for (const askKey of getActiveAskKeys(activeSession)) {
      void hydrateKey(askKey);
    }
  });

  const unsubscribeAsk = useAsk.subscribe((state, prev) => {
    if (disposed || state.byRequest === prev.byRequest) return;
    const activeSession = getActiveKey();
    for (const askKey of getActiveAskKeys(activeSession)) {
      void hydrateKey(askKey);
    }
  });

  const sweepExpired = async (): Promise<string[]> => {
    if (disposed) return [];
    lastSweepAt = now();
    const expired = await track(storage.sweepExpired());
    if (disposed || expired.length === 0) return expired;

    const removable = expired.filter(
      (key) => !isCurrentlyActiveKey(key) && !pendingWrites.has(key),
    );
    if (removable.length > 0) {
      applyExternalDraftPatch((current) => {
        let changed = false;
        const next = { ...current };
        for (const key of removable) {
          if (key in next) {
            delete next[key];
            changed = true;
          }
        }
        return changed ? next : null;
      });
    }
    return expired;
  };

  const pruneSessions = async (liveSessionIds: ReadonlySet<string>): Promise<string[]> => {
    if (disposed) return [];
    const protectedKeys = new Set<string>(getProtectedKeys());
    for (const key of pendingWrites.keys()) protectedKeys.add(key);
    const pruned = await track(storage.pruneSessions(liveSessionIds, protectedKeys));
    if (disposed || pruned.length === 0) return pruned;

    applyExternalDraftPatch((current) => {
      let changed = false;
      const next = { ...current };
      for (const key of pruned) {
        if (key in next && !pendingWrites.has(key)) {
          delete next[key];
          changed = true;
        }
      }
      return changed ? next : null;
    });
    return pruned;
  };

  const onChannelMessage = (event: MessageEvent): void => {
    if (disposed) return;
    const msg = event.data as Partial<BroadcastMessage> | null;
    if (!msg || typeof msg !== "object" || msg.senderId === senderId) return;

    if (msg.type === "staged" && msg.key && Array.isArray(msg.revisions)) {
      const key = msg.key;
      const current = useComposer.getState().drafts[key];
      if (current && msg.revisions.includes(draftRevision(current))) {
        cancelPending(key);
        persisted.delete(key);
        applyExternalDraftPatch((drafts) => {
          const next = { ...drafts };
          delete next[key];
          return next;
        });
      }
      return;
    }
    if (msg.type === "deleted" && Array.isArray(msg.keys)) {
      const keys = msg.keys.filter(
        (key): key is string => typeof key === "string" && !pendingWrites.has(key),
      );
      if (keys.length === 0) return;
      storage.forgetFromIndex(keys);
      for (const key of keys) {
        lastWarningByKey.delete(key);
        remoteUpdatedKeys.delete(key);
      }
      applyExternalDraftPatch((current) => {
        let changed = false;
        const next = { ...current };
        for (const key of keys) {
          if (key in next) {
            delete next[key];
            changed = true;
          }
        }
        return changed ? next : null;
      });
      return;
    }

    if (msg.type === "updated" && typeof msg.key === "string") {
      const targetKey = msg.key;
      // 尚未加载到本页内存的后台会话不主动拉入堆内存，仅做标记待用户切换时按需读取。
      if (!loadedKeys.has(targetKey)) {
        remoteUpdatedKeys.add(targetKey);
        return;
      }
      // 不抢占本页当前正在编辑或正在查看的会话输入框光标；仅同步已加载的后台会话。
      if (pendingWrites.has(targetKey) || isCurrentlyActiveKey(targetKey)) return;
      const versionAtStart = touchedVersions.get(targetKey) ?? 0;
      void track(
        storage.loadOne(targetKey).then((record) => {
          if (
            disposed ||
            !record ||
            pendingWrites.has(targetKey) ||
            isCurrentlyActiveKey(targetKey) ||
            (touchedVersions.get(targetKey) ?? 0) !== versionAtStart
          ) {
            return;
          }
          persisted.set(targetKey, draftRevision(record.draft));
          applyExternalDraftPatch((current) => ({
            ...current,
            [targetKey]: record.draft,
          }));
        }),
      );
    }
  };

  channel?.addEventListener("message", onChannelMessage);

  const onPageHide = (): void => {
    void flush();
  };

  const onVisibilityChange = (): void => {
    if (typeof document === "undefined") return;
    if (document.visibilityState === "hidden") {
      void flush();
    } else if (document.visibilityState === "visible" && now() - lastSweepAt >= sweepIntervalMs) {
      void sweepExpired();
    }
  };

  if (attachWindowEvents && typeof window !== "undefined") {
    window.addEventListener("pagehide", onPageHide);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
  }

  // 启动阶段仅加载轻量目录（完成过期清扫与配额统计）并按需恢复当前活跃会话与展开态 Ask 草稿。
  const ready = track(
    storage
      .loadCatalog()
      .then(() => {
        catalogLoaded = true;
        if (disposed) return;
        return hydrateSessionAndAsks(getActiveKey());
      })
      .catch(() => {
        catalogLoaded = true;
      }),
  );

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    unsubscribe();
    unsubscribeTabs();
    unsubscribeTranscript();
    unsubscribeAsk();
    for (const entry of pendingWrites.values()) clearTimeout(entry.timer);
    pendingWrites.clear();
    inflightHydrations.clear();
    channel?.removeEventListener("message", onChannelMessage);
    channel?.close?.();
    if (attachWindowEvents && typeof window !== "undefined") {
      window.removeEventListener("pagehide", onPageHide);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
    }
  };

  const stage: ComposerPersistenceController["stage"] = async (key, source, write) => {
    await ready;
    if (source && pendingWrites.get(key)?.draft === source) cancelPending(key);
    await Promise.all([...inflightOps]);
    const previous =
      source && useComposer.getState().drafts[key] === source ? persisted.get(key) : undefined;
    try {
      await write(previous);
      if (source) {
        if (previous === persisted.get(key)) persisted.delete(key);
        broadcast({
          type: "staged",
          key,
          revisions: previous ? [draftRevision(source), previous] : [draftRevision(source)],
          senderId,
        });
      }
    } catch (error) {
      if (source && useComposer.getState().drafts[key] === source) scheduleSave(key, source, true);
      throw error;
    }
    storage.forgetFromIndex([key]);
  };

  const replaceLocal = (key: string, draft: Draft) => {
    applyingExternal = true;
    touchedVersions.set(key, (touchedVersions.get(key) ?? 0) + 1);
    loadedKeys.add(key);
    if (sanitizeDraftForStorage(key, draft)) persisted.set(key, draftRevision(draft));
    else persisted.delete(key);
    try {
      useComposer.getState().restore(key, draft);
    } finally {
      applyingExternal = false;
    }
  };

  return { ready, hydrateKey, flush, stage, replaceLocal, sweepExpired, pruneSessions, dispose };
}

let activeController: ComposerPersistenceController | null = null;

/** 启用全局输入框草稿本地持久化（幂等；IndexedDB 不可用时静默回退到纯内存）。 */
export function initComposerPersistence(): ComposerPersistenceController | null {
  if (activeController) return activeController;
  const backend = createIndexedDbDraftBackend();
  if (!backend) return null;
  const channel =
    typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(CHANNEL_NAME);
  activeController = createComposerPersistence({
    storage: new DraftStorage(backend),
    channel,
  });
  return activeController;
}

/** 服务端刷新完整会话列表后联动清理已被删除的孤儿会话草稿。 */
export function pruneComposerDrafts(liveSessionIds: ReadonlySet<string>): void {
  if (!activeController) return;
  void activeController.pruneSessions(liveSessionIds);
}

initComposerPersistence();
