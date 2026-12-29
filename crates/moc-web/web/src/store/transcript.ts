// 每个已打开会话的视图（SessionView），以及有序 session/update 路由与 Core 托管交互队列。
//
// 权限与提问由 `session/attach` 快照与
// `interaction_requested` / `interaction_resolved` 驱动，通过 `session/interaction_reply` 结算。

import { enablePatches, produceWithPatches } from "immer";
import { toast } from "sonner";
import { create, type StateCreator } from "zustand";
import {
  type BlockPatchInfo,
  buildSessionArtifactTitles,
  type SessionArtifactTitleMap,
  updateSessionArtifactTitles,
} from "@/lib/artifacts";
import { recordBlockChange } from "@/lib/block-changes";
import { t } from "@/lib/i18n";
import { notifySessionAlert } from "@/lib/session-notify";
import {
  appendLocalStatus,
  appendLocalUser,
  applyUpdate,
  createView,
  interruptLive,
  isCompacting,
  rollbackLocalUser,
  type SessionView,
  syncJobsSnapshot,
  type UserAttachment,
} from "@/lib/transcript-model";
import { invalidateGitBranch } from "@/lib/use-git-branch";
import { isWindowActive, subscribeWindowActivity } from "@/lib/window-activity";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import type {
  AgentListResult,
  AskParams,
  AskResult,
  ContextUsageResult,
  ImageSource,
  JobListResult,
  PendingInteraction,
  PermissionRequestParams,
  SessionInfo,
  SessionInteractionReplyResult,
  SessionStatusSummary,
  SessionUpdate,
  SessionUpdateParams,
} from "@/protocol/types";
import { cleanupAskSession, useAsk } from "./ask";
import { usePanel } from "./panel";
import { useSessionMeta } from "./session-meta";
import { useSessions } from "./sessions";
import { subscribeSessionUpdate } from "./subscriptions";
import { isViewingSession } from "./tabs";
import { clearThreadScroll } from "./thread-scroll";
import { useUi } from "./ui";
import { cancelAllViewReads, cancelViewReads, startViewReads, viewReadSignal } from "./view-reads";

export type Activity = { running: boolean };

/** 高频流式状态切片（60Hz 增量更新），仅由对话流与按需浮层订阅。 */
export type SessionStreamingState = Pick<SessionView, "blocks" | "live" | "seq">;

/** 稳定会话元数据切片，避免流式文本/思考增量触发顶栏、侧栏与状态条重渲染。 */
export type SessionMetaState = Pick<
  SessionView,
  | "info"
  | "plans"
  | "diffs"
  | "agents"
  | "running"
  | "readOnly"
  | "holder"
  | "swarm"
  | "todos"
  | "jobs"
>;

export type TranscriptState = {
  bySession: Record<string, SessionView>;
  streamBySession: Record<string, SessionStreamingState>;
  metaBySession: Record<string, SessionMetaState>;
  /** 按会话与工件 URI 增量维护的可读标题索引，避免流式增量期重复扫描块与解析 JSON。 */
  artifactTitles: Record<string, SessionArtifactTitleMap>;
  /** 未打开会话也要显示的运行标记（侧栏状态点）。 */
  activity: Record<string, Activity>;
  permissions: Record<string, PermissionRequestParams[]>;
  asks: Record<string, AskParams[]>;
  ensureView: (info: SessionInfo) => void;
  mutate: (sessionId: string, recipe: (view: SessionView) => void) => void;
  drop: (sessionId: string) => void;
  localUser: (
    sessionId: string,
    text: string,
    images: ImageSource[],
    attachments?: UserAttachment[],
  ) => string | null;
  rollbackLocalUser: (sessionId: string, blockId: string) => boolean;
  localStatus: (sessionId: string, tone: "info" | "warn" | "error", text: string) => void;
  failPrompt: (sessionId: string) => void;
  /** 仅用于测试或显式本地中止。 */
  interruptAll: () => void;
};

enablePatches();

const syncedStates = new WeakSet<TranscriptState>();
const FULL_REPLACE_PATCH: BlockPatchInfo = {
  fullReplace: true,
  minIndex: 0,
  touchedIndices: new Set<number>(),
};

function pickStreaming(view: SessionView): SessionStreamingState {
  return {
    blocks: view.blocks,
    live: view.live,
    seq: view.seq,
  };
}

function sameStreaming(prev: SessionStreamingState | undefined, view: SessionView): boolean {
  return (
    prev !== undefined &&
    prev.blocks === view.blocks &&
    prev.live === view.live &&
    prev.seq === view.seq
  );
}

function pickMeta(view: SessionView): SessionMetaState {
  return {
    info: view.info,
    plans: view.plans,
    diffs: view.diffs,
    agents: view.agents,
    running: view.running,
    readOnly: view.readOnly,
    holder: view.holder,
    swarm: view.swarm,
    todos: view.todos,
    jobs: view.jobs,
  };
}

function sameMeta(prev: SessionMetaState | undefined, view: SessionView): boolean {
  return (
    prev !== undefined &&
    prev.info === view.info &&
    prev.plans === view.plans &&
    prev.diffs === view.diffs &&
    prev.agents === view.agents &&
    prev.running === view.running &&
    prev.readOnly === view.readOnly &&
    prev.holder === view.holder &&
    prev.swarm === view.swarm &&
    prev.todos === view.todos &&
    prev.jobs === view.jobs
  );
}

/** 仅对发生字段引用变化的会话重建对应切片，未变切片保持原引用避免无关订阅重渲染。 */
function syncSlicesForIds(
  prevStream: Record<string, SessionStreamingState>,
  prevMeta: Record<string, SessionMetaState>,
  nextBySession: Record<string, SessionView>,
  ids: Iterable<string>,
): {
  streamBySession: Record<string, SessionStreamingState>;
  metaBySession: Record<string, SessionMetaState>;
} {
  let streamBySession = prevStream;
  let metaBySession = prevMeta;
  let streamCloned = false;
  let metaCloned = false;

  for (const id of ids) {
    const view = nextBySession[id];
    if (!view) {
      if (id in streamBySession) {
        if (!streamCloned) {
          streamBySession = { ...streamBySession };
          streamCloned = true;
        }
        delete streamBySession[id];
      }
      if (id in metaBySession) {
        if (!metaCloned) {
          metaBySession = { ...metaBySession };
          metaCloned = true;
        }
        delete metaBySession[id];
      }
      continue;
    }

    if (!sameStreaming(streamBySession[id], view)) {
      if (!streamCloned) {
        streamBySession = { ...streamBySession };
        streamCloned = true;
      }
      streamBySession[id] = pickStreaming(view);
    }

    if (!sameMeta(metaBySession[id], view)) {
      if (!metaCloned) {
        metaBySession = { ...metaBySession };
        metaCloned = true;
      }
      metaBySession[id] = pickMeta(view);
    }
  }

  return { streamBySession, metaBySession };
}

/** 回退路径（直接替换 `bySession` 时）按会话块引用变化同步 `artifactTitles`。 */
function syncArtifactTitlesForIds(
  prevArtifactTitles: Record<string, SessionArtifactTitleMap>,
  prevBySession: Record<string, SessionView>,
  nextBySession: Record<string, SessionView>,
  ids: Iterable<string>,
): Record<string, SessionArtifactTitleMap> {
  let artifactTitles = prevArtifactTitles;
  let cloned = false;

  for (const id of ids) {
    const nextView = nextBySession[id];
    if (!nextView) {
      if (id in artifactTitles) {
        if (!cloned) {
          artifactTitles = { ...artifactTitles };
          cloned = true;
        }
        delete artifactTitles[id];
      }
      continue;
    }
    const prevView = prevBySession[id];
    const prevMap = artifactTitles[id];
    if (prevView && prevView.blocks === nextView.blocks && prevMap !== undefined) continue;
    const nextMap = buildSessionArtifactTitles(nextView.blocks, prevMap);
    if (nextMap !== prevMap) {
      if (!cloned) {
        artifactTitles = { ...artifactTitles };
        cloned = true;
      }
      artifactTitles[id] = nextMap;
    }
  }

  return artifactTitles;
}

function withBlockChanges(recipe: (state: TranscriptState) => void) {
  return (state: TranscriptState): TranscriptState => {
    const [produced, patches] = produceWithPatches(state, recipe);
    const changed = new Map<string, number>();
    const patchBySession = new Map<
      string,
      { fullReplace: boolean; minIndex: number; touchedIndices: Set<number> }
    >();
    const touchedSessions = new Set<string>();
    let fullBySessionReplace = false;

    const ensurePatch = (sessionId: string) => {
      let info = patchBySession.get(sessionId);
      if (!info) {
        info = {
          fullReplace: false,
          minIndex: Number.POSITIVE_INFINITY,
          touchedIndices: new Set(),
        };
        patchBySession.set(sessionId, info);
      }
      return info;
    };

    for (const { path } of patches) {
      if (path[0] !== "bySession") continue;
      if (path.length === 1) {
        fullBySessionReplace = true;
        continue;
      }
      if (typeof path[1] !== "string") continue;
      const sessionId = path[1];
      touchedSessions.add(sessionId);
      if (path.length === 2) {
        const info = ensurePatch(sessionId);
        info.fullReplace = true;
        info.minIndex = 0;
        changed.set(sessionId, 0);
        continue;
      }
      if (path[2] !== "blocks") continue;
      const info = ensurePatch(sessionId);
      if (path.length === 3 || typeof path[3] !== "number") {
        info.fullReplace = true;
        info.minIndex = 0;
        changed.set(sessionId, 0);
      } else {
        const idx = path[3];
        info.touchedIndices.add(idx);
        if (idx < info.minIndex) info.minIndex = idx;
        changed.set(sessionId, Math.min(changed.get(sessionId) ?? idx, idx));
      }
    }

    for (const [sessionId, from] of changed) {
      const previous = state.bySession[sessionId]?.blocks;
      const blocks = produced.bySession[sessionId]?.blocks;
      if (previous && blocks) recordBlockChange(previous, blocks, from);
    }

    if (!fullBySessionReplace && touchedSessions.size === 0) {
      syncedStates.add(produced);
      return produced;
    }

    const ids = fullBySessionReplace
      ? new Set([...Object.keys(state.bySession), ...Object.keys(produced.bySession)])
      : touchedSessions;

    const { streamBySession, metaBySession } = syncSlicesForIds(
      state.streamBySession,
      state.metaBySession,
      produced.bySession,
      ids,
    );

    let artifactTitles = state.artifactTitles;
    let titlesCloned = false;
    for (const id of ids) {
      const nextView = produced.bySession[id];
      if (!nextView) {
        if (id in artifactTitles) {
          if (!titlesCloned) {
            artifactTitles = { ...artifactTitles };
            titlesCloned = true;
          }
          delete artifactTitles[id];
        }
        continue;
      }
      const prevView = state.bySession[id];
      const prevMap = artifactTitles[id];
      if (prevView && prevView.blocks === nextView.blocks && prevMap !== undefined) continue;
      const patchInfo = fullBySessionReplace
        ? FULL_REPLACE_PATCH
        : (patchBySession.get(id) ?? FULL_REPLACE_PATCH);
      const nextMap = updateSessionArtifactTitles(
        prevMap,
        prevView?.blocks,
        nextView.blocks,
        patchInfo,
      );
      if (nextMap !== prevMap) {
        if (!titlesCloned) {
          artifactTitles = { ...artifactTitles };
          titlesCloned = true;
        }
        artifactTitles[id] = nextMap;
      }
    }

    const next =
      streamBySession === produced.streamBySession &&
      metaBySession === produced.metaBySession &&
      artifactTitles === produced.artifactTitles
        ? produced
        : { ...produced, streamBySession, metaBySession, artifactTitles };
    syncedStates.add(next);
    return next;
  };
}

/** 回退同步直接 `useTranscript.setState({ bySession })` 或 `{ ...state, bySession }` 写入（主要用于测试夹具）。 */
function withSliceSync<T extends TranscriptState>(
  config: StateCreator<T, [], []>,
): StateCreator<T, [], []> {
  return (_set, get, api) => {
    const rawSetState = api.setState;
    const wrappedSetState: typeof api.setState = (partial, replace) => {
      const apply = (state: T): T | Partial<T> => {
        const resolved = typeof partial === "function" ? partial(state) : partial;
        if (!resolved || typeof resolved !== "object") return resolved;
        if (syncedStates.has(resolved as TranscriptState)) return resolved;
        if (
          "bySession" in resolved &&
          resolved.bySession !== undefined &&
          resolved.bySession !== state.bySession &&
          (!("streamBySession" in resolved) ||
            resolved.streamBySession === state.streamBySession) &&
          (!("metaBySession" in resolved) || resolved.metaBySession === state.metaBySession) &&
          (!("artifactTitles" in resolved) || resolved.artifactTitles === state.artifactTitles)
        ) {
          const ids = new Set([
            ...Object.keys(state.bySession),
            ...Object.keys(resolved.bySession),
          ]);
          const slices = syncSlicesForIds(
            state.streamBySession,
            state.metaBySession,
            resolved.bySession,
            ids,
          );
          const artifactTitles = syncArtifactTitlesForIds(
            state.artifactTitles,
            state.bySession,
            resolved.bySession,
            ids,
          );
          return { ...resolved, ...slices, artifactTitles };
        }
        return resolved;
      };
      if (replace === true) {
        rawSetState((state) => apply(state) as T, true);
      } else {
        rawSetState((state) => apply(state));
      }
    };
    api.setState = wrappedSetState;
    return config(wrappedSetState, get, api);
  };
}

/** 由 lifecycle 注入只读重载函数，避免 transcript ↔ lifecycle 循环依赖。 */
let readOnlyReloader: ((sessionId: string) => Promise<void>) | null = null;
export function setReadOnlyReloader(fn: (sessionId: string) => Promise<void>): void {
  readOnlyReloader = fn;
}

type InteractionMeta = {
  interactionId: string;
  sessionId: string;
  operationId: string;
  requestId: string;
  kind: "permission" | "ask";
};

const interactionByRequestId = new Map<string, InteractionMeta>();
const interactionById = new Map<string, InteractionMeta>();

function trackInteraction(meta: InteractionMeta): void {
  interactionByRequestId.set(meta.requestId, meta);
  interactionById.set(meta.interactionId, meta);
}

function untrackByRequestId(requestId: string): void {
  const meta = interactionByRequestId.get(requestId);
  if (meta) {
    interactionByRequestId.delete(requestId);
    interactionById.delete(meta.interactionId);
  }
}

function untrackSessionInteractions(sessionId: string): void {
  for (const [requestId, meta] of interactionByRequestId) {
    if (meta.sessionId === sessionId) {
      interactionByRequestId.delete(requestId);
      interactionById.delete(meta.interactionId);
    }
  }
}

export const useTranscript = create<TranscriptState>()(
  withSliceSync((set) => ({
    bySession: {},
    streamBySession: {},
    metaBySession: {},
    artifactTitles: {},
    activity: {},
    permissions: {},
    asks: {},
    ensureView: (info) => {
      startViewReads(info.id);
      set(
        withBlockChanges((state: TranscriptState) => {
          const existing = state.bySession[info.id];
          if (existing) existing.info = info;
          else state.bySession[info.id] = createView(info);
        }),
      );
    },
    mutate: (sessionId, recipe) => {
      flushDeltas();
      set(
        withBlockChanges((state: TranscriptState) => {
          const view = state.bySession[sessionId];
          if (view) recipe(view);
        }),
      );
    },
    drop: (sessionId) => {
      cancelViewReads(sessionId);
      clearThreadScroll(sessionId);
      flushDeltas();
      untrackSessionInteractions(sessionId);
      set(
        withBlockChanges((state: TranscriptState) => {
          // 只读子会话脱离观察后不再接收结束事件，不能残留运行标记。
          if (state.bySession[sessionId]?.info.parent_session_id) delete state.activity[sessionId];
          delete state.bySession[sessionId];
          delete state.permissions[sessionId];
          delete state.asks[sessionId];
        }),
      );
    },
    localUser: (sessionId, text, images, attachments) => {
      flushDeltas();
      let created: string | null = null;
      set(
        withBlockChanges((state: TranscriptState) => {
          const view = state.bySession[sessionId];
          if (view) created = appendLocalUser(view, text, images, attachments);
        }),
      );
      return created;
    },
    rollbackLocalUser: (sessionId, blockId) => {
      flushDeltas();
      let removed = false;
      set(
        withBlockChanges((state: TranscriptState) => {
          const view = state.bySession[sessionId];
          if (view) removed = rollbackLocalUser(view, blockId);
        }),
      );
      return removed;
    },
    localStatus: (sessionId, tone, text) => {
      flushDeltas();
      set(
        withBlockChanges((state: TranscriptState) => {
          const view = state.bySession[sessionId];
          if (view) appendLocalStatus(view, tone, text);
        }),
      );
    },
    failPrompt: (sessionId) => {
      flushDeltas();
      const prev = useTranscript.getState();
      const wasRunning = Boolean(
        prev.activity[sessionId]?.running || prev.bySession[sessionId]?.running,
      );
      set(
        withBlockChanges((state: TranscriptState) => {
          delete state.activity[sessionId];
          const view = state.bySession[sessionId];
          if (!view) return;
          if (view.live) {
            applyUpdate(view, {
              type: "prompt_finished",
              prompt_id: view.live.promptId,
              message: { role: "Assistant", content: [] },
              finish_reason: { Other: "error" },
              usage: { input_tokens: 0, output_tokens: 0 },
            });
          } else {
            view.running = false;
          }
          view.activeOperationId = null;
          view.activeOperationKind = null;
        }),
      );
      if (wasRunning && shouldMarkUnread(sessionId)) {
        useSessionMeta.getState().markUnread(sessionId);
      }
    },
    interruptAll: () => {
      cancelAllViewReads();
      flushDeltas();
      interactionByRequestId.clear();
      interactionById.clear();
      set(
        withBlockChanges((state: TranscriptState) => {
          for (const view of Object.values(state.bySession)) {
            interruptLive(view);
            view.activeOperationId = null;
            view.activeOperationKind = null;
          }
          state.activity = {};
          state.permissions = {};
          state.asks = {};
        }),
      );
    },
  })),
);

/** 自动压缩跟随会话视图，不能把快照中的阶段标记写进手动 RPC 的防重入状态。 */
export function useSessionCompacting(sessionId: string | null): boolean {
  const active = useTranscript(
    (state) => sessionId !== null && isCompacting(state.bySession[sessionId]),
  );
  const pending = useUi(
    (state) => sessionId !== null && Boolean(state.compactingSessions[sessionId]),
  );
  return active || pending;
}

// ---------- session/update 路由 ----------

type PendingUpdate = { params: SessionUpdateParams; at: number };
const pendingUpdates: PendingUpdate[] = [];
let deltaTimer: ReturnType<typeof setTimeout> | undefined;
let pendingChars = 0;
const MAX_BATCHED_UPDATES = 64;
/** 前台保持单帧 16ms 合批；窗口失焦/后台时降频至 250ms（4Hz），切回前台立刻冲刷。 */
const DELTA_FLUSH_ACTIVE_MS = 16;
const DELTA_FLUSH_INACTIVE_MS = 250;

function deltaFlushIntervalMs(): number {
  return isWindowActive() ? DELTA_FLUSH_ACTIVE_MS : DELTA_FLUSH_INACTIVE_MS;
}

if (typeof window !== "undefined") {
  subscribeWindowActivity((active) => {
    if (active && pendingUpdates.length > 0) {
      flushDeltas();
    }
  });
}

function isBatchedNestedUpdate(update: SessionUpdate): boolean {
  return (
    update.type === "tool_progress" ||
    ((update.type === "tool_started" || update.type === "tool_finished") &&
      Boolean(update.parent_tool_call_id))
  );
}

/**
 * 稳态流式 `assistant_delta`（文本/思考追加到已有活动块）与已有非 `execute` `tool_preview` 块更新的零 Immer 快路径：
 * 直接浅克隆 `bySession` / `view` / `blocks` 与单个受影响块并同步 `streamBySession`，
 * 跳过高频 Immer Proxy 构建与 patch 树分配；任一前提不满足时返回 null 回退 `withBlockChanges`。
 */
function tryFastFlushDeltas(
  state: TranscriptState,
  pending: readonly PendingUpdate[],
): TranscriptState | null {
  type FastOp =
    | {
        sessionId: string;
        kind: "text" | "reasoning";
        blockIndex: number;
        delta: string;
        at: number;
      }
    | {
        sessionId: string;
        kind: "tool_preview";
        blockIndex: number;
        previewId: string;
        name: string | undefined;
        preview: Extract<SessionUpdate, { type: "tool_preview" }>["preview"];
      };
  let ops: FastOp[] | null = null;

  for (let i = 0; i < pending.length; i++) {
    const { params, at } = pending[i];
    const update = params.update;
    const view = state.bySession[params.session_id];
    if (!view) continue;

    if (update.type === "tool_preview") {
      const live = view.live;
      if (!live || live.promptId !== update.prompt_id) return null;
      if (view.hasProviderWaitNotice || view.hasTransientNotice) return null;
      if (live.providerWait !== undefined || live.retryWait !== undefined) return null;
      const path = view.activeToolPaths[update.preview_id];
      if (path?.length !== 1) return null;
      const idx = path[0];
      const block = view.blocks[idx];
      if (block?.kind !== "tool" || block.toolCallId !== update.preview_id) return null;
      const effectiveName = update.name ?? block.name;
      // `execute` 预览需要同步嵌套子调用树，回退常规路径处理。
      if (effectiveName === "execute") return null;
      if (!ops) ops = [];
      ops.push({
        sessionId: params.session_id,
        kind: "tool_preview",
        blockIndex: idx,
        previewId: update.preview_id,
        name: update.name ?? undefined,
        preview: update.preview,
      });
      continue;
    }

    if (update.type !== "assistant_delta") return null;
    const delta = update.delta;
    if (delta.type !== "text" && delta.type !== "reasoning") return null;
    if (delta.type === "text" && !delta.delta) continue;

    const live = view.live;
    if (!live || live.promptId !== update.prompt_id) return null;
    if (view.hasProviderWaitNotice || view.hasTransientNotice) return null;
    if (live.providerWait !== undefined || live.retryWait !== undefined) return null;

    const sourceId = update.block_id ?? undefined;
    if (delta.type === "reasoning") {
      const idx = live.reasoningIndex;
      if (!live.reasoningId || idx === undefined) return null;
      const block = view.blocks[idx];
      if (
        block?.kind !== "reasoning" ||
        block.id !== live.reasoningId ||
        block.durationMs !== undefined
      ) {
        return null;
      }
      if (sourceId !== undefined && sourceId !== live.reasoningSourceId) return null;
      if (!ops) ops = [];
      ops.push({
        sessionId: params.session_id,
        kind: "reasoning",
        blockIndex: idx,
        delta: delta.delta,
        at,
      });
    } else {
      if (live.reasoningId !== undefined) return null;
      const idx = live.textIndex;
      if (!live.textId || idx === undefined) return null;
      const block = view.blocks[idx];
      if (block?.kind !== "text" || block.id !== live.textId) return null;
      if (sourceId !== undefined && block.sourceId !== sourceId) return null;
      if (!ops) ops = [];
      ops.push({
        sessionId: params.session_id,
        kind: "text",
        blockIndex: idx,
        delta: delta.delta,
        at,
      });
    }
  }

  if (!ops) return state;

  const bySession = { ...state.bySession };
  const streamBySession = { ...state.streamBySession };
  let artifactTitles = state.artifactTitles;
  let titlesCloned = false;

  // 按会话汇总变更（常见仅 1–2 个会话），同一会话内按顺序叠写浅克隆后的 blocks。
  const touched = new Map<
    string,
    {
      prevView: SessionView;
      blocks: SessionView["blocks"];
      minIndex: number;
      touchedIndices: Set<number>;
      checkArtifacts: boolean;
    }
  >();

  for (let i = 0; i < ops.length; i++) {
    const op = ops[i];
    let entry = touched.get(op.sessionId);
    if (!entry) {
      const prevView = state.bySession[op.sessionId];
      entry = {
        prevView,
        blocks: prevView.blocks.slice(),
        minIndex: op.blockIndex,
        touchedIndices: new Set<number>([op.blockIndex]),
        checkArtifacts: state.artifactTitles[op.sessionId] === undefined,
      };
      touched.set(op.sessionId, entry);
    } else {
      if (op.blockIndex < entry.minIndex) entry.minIndex = op.blockIndex;
      entry.touchedIndices.add(op.blockIndex);
    }

    const current = entry.blocks[op.blockIndex];
    if (op.kind === "reasoning" && current.kind === "reasoning") {
      entry.blocks[op.blockIndex] = { ...current, text: current.text + op.delta };
    } else if (op.kind === "text" && current.kind === "text") {
      const nextText = current.text + op.delta;
      if (
        !entry.checkArtifacts &&
        (nextText.includes("artifact://") || current.text.includes("artifact://"))
      ) {
        entry.checkArtifacts = true;
      }
      entry.blocks[op.blockIndex] = { ...current, text: nextText, endMs: op.at };
    } else if (op.kind === "tool_preview" && current.kind === "tool") {
      entry.blocks[op.blockIndex] = {
        ...current,
        sourceId: op.previewId,
        name: op.name ?? current.name,
        status: "generating",
        preview: op.preview,
      };
    }
  }

  for (const [sessionId, entry] of touched) {
    const nextView: SessionView = { ...entry.prevView, blocks: entry.blocks };
    recordBlockChange(entry.prevView.blocks, entry.blocks, entry.minIndex);
    bySession[sessionId] = nextView;
    streamBySession[sessionId] = pickStreaming(nextView);

    if (entry.checkArtifacts) {
      const prevMap = artifactTitles[sessionId];
      const nextMap = updateSessionArtifactTitles(prevMap, entry.prevView.blocks, entry.blocks, {
        fullReplace: false,
        minIndex: entry.minIndex,
        touchedIndices: entry.touchedIndices,
      });
      if (nextMap !== prevMap) {
        if (!titlesCloned) {
          artifactTitles = { ...artifactTitles };
          titlesCloned = true;
        }
        artifactTitles[sessionId] = nextMap;
      }
    }
  }

  const next: TranscriptState =
    artifactTitles === state.artifactTitles
      ? { ...state, bySession, streamBySession }
      : { ...state, bySession, streamBySession, artifactTitles };
  syncedStates.add(next);
  return next;
}

/** 合并同帧增量与高频嵌套子工具事件；顶层工具、结束、回退与快照提交之前必须落地。 */
export function flushDeltas(): void {
  if (deltaTimer !== undefined) clearTimeout(deltaTimer);
  deltaTimer = undefined;
  if (pendingUpdates.length === 0) return;
  const pending = pendingUpdates.splice(0, pendingUpdates.length);
  pendingChars = 0;
  useTranscript.setState((state) => {
    const fast = tryFastFlushDeltas(state, pending);
    if (fast !== null) return fast;
    return withBlockChanges((draft: TranscriptState) => {
      for (const { params, at } of pending) {
        const view = draft.bySession[params.session_id];
        if (view) applyUpdate(view, params.update, at);
      }
    })(state);
  });
}

/** 丢弃指定会话尚未落地的缓冲更新（应用新快照前调用，防止旧流增量污染新快照）。 */
export function discardPendingDeltas(sessionId: string): void {
  let write = 0;
  for (let read = 0; read < pendingUpdates.length; read++) {
    const entry = pendingUpdates[read];
    if (entry.params.session_id !== sessionId) {
      pendingUpdates[write++] = entry;
    }
  }
  pendingUpdates.length = write;
  if (write === 0) {
    if (deltaTimer !== undefined) clearTimeout(deltaTimer);
    deltaTimer = undefined;
    pendingChars = 0;
  }
}

/** 不会切换仓库 HEAD 分支的常规文件/只读/会话控制工具；其余工具（bash、execute、子代理、插件/MCP）结束立即刷新分支。 */
const GIT_SAFE_READONLY_TOOLS = new Set([
  "read",
  "write",
  "edit",
  "grep",
  "find",
  "todo",
  "plan",
  "ask",
  "webfetch",
  "job",
]);

function mayChangeGitBranch(update: SessionUpdate): boolean {
  if (
    update.type === "job_finished" ||
    update.type === "prompt_finished" ||
    update.type === "agent_result"
  ) {
    return true;
  }
  if (update.type === "tool_finished") {
    return !GIT_SAFE_READONLY_TOOLS.has(update.name);
  }
  if (update.type === "agent_status_changed") {
    return (
      update.status === "completed" ||
      update.status === "stopped" ||
      update.status === "failed" ||
      update.status === "idle"
    );
  }
  return false;
}

function sessionCwd(sessionId: string): string | undefined {
  const open = useTranscript.getState().bySession[sessionId]?.info.cwd;
  if (open) return open;
  const sessions = useSessions.getState();
  return sessions.extra[sessionId]?.cwd ?? sessions.list.find((item) => item.id === sessionId)?.cwd;
}

/** 仅对顶层会话且用户当前未停留在其会话视图时标未读（子代理不进侧栏）。 */
function shouldMarkUnread(sessionId: string): boolean {
  if (!sessionId || sessionId === "draft-session") return false;
  const openParent = useTranscript.getState().bySession[sessionId]?.info.parent_session_id;
  if (openParent) return false;
  const sessions = useSessions.getState();
  const known = sessions.extra[sessionId] ?? sessions.list.find((item) => item.id === sessionId);
  return !known?.parent_session_id && !isViewingSession(sessionId);
}

/** 页面在后台或未停留在目标会话时，复用全局通知协调器去重提醒待处理请求。 */
function notifyBackground(sessionId: string, title: string, body: string, dedupeKey: string): void {
  notifySessionAlert(sessionId, title, body, dedupeKey);
}

/** 用 `session/attach` 快照中的待决交互列表原子替换该会话的权限/提问队列。 */
export function hydratePendingInteractions(
  sessionId: string,
  interactions: PendingInteraction[],
): void {
  untrackSessionInteractions(sessionId);
  const previousAsks = useTranscript.getState().asks[sessionId];
  const permissions: PermissionRequestParams[] = [];
  const asks: AskParams[] = [];
  for (const interaction of interactions) {
    if (interaction.payload.kind === "permission") {
      const params = interaction.payload.params;
      if (!permissions.some((item) => item.request_id === params.request_id)) {
        permissions.push(params);
        trackInteraction({
          interactionId: interaction.interaction_id,
          sessionId: interaction.session_id,
          operationId: interaction.operation_id,
          requestId: params.request_id,
          kind: "permission",
        });
      }
    } else if (interaction.payload.kind === "ask") {
      const params = interaction.payload.params;
      if (!asks.some((item) => item.request_id === params.request_id)) {
        asks.push(params);
        trackInteraction({
          interactionId: interaction.interaction_id,
          sessionId: interaction.session_id,
          operationId: interaction.operation_id,
          requestId: params.request_id,
          kind: "ask",
        });
      }
    }
  }
  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      if (permissions.length > 0) state.permissions[sessionId] = permissions;
      else delete state.permissions[sessionId];
      if (asks.length > 0) state.asks[sessionId] = asks;
      else delete state.asks[sessionId];
    }),
  );
  // 重连快照也可能是本端首次获知提问已结算。仍在等待的请求保留草稿。
  for (const request of previousAsks ?? []) {
    if (!interactionByRequestId.has(request.request_id)) cleanupAskSession(request);
  }
}

function enqueueInteraction(interaction: PendingInteraction): void {
  const targetSession = interaction.session_id;
  if (interaction.payload.kind === "permission") {
    const params = interaction.payload.params;
    trackInteraction({
      interactionId: interaction.interaction_id,
      sessionId: targetSession,
      operationId: interaction.operation_id,
      requestId: params.request_id,
      kind: "permission",
    });
    useTranscript.setState(
      withBlockChanges((state: TranscriptState) => {
        const list = state.permissions[targetSession] ?? [];
        if (!list.some((item) => item.request_id === params.request_id)) {
          state.permissions[targetSession] = [...list, params];
        }
      }),
    );
    notifyBackground(targetSession, t("notify.permission"), params.title, "waiting:permission");
  } else if (interaction.payload.kind === "ask") {
    const params = interaction.payload.params;
    trackInteraction({
      interactionId: interaction.interaction_id,
      sessionId: targetSession,
      operationId: interaction.operation_id,
      requestId: params.request_id,
      kind: "ask",
    });
    useTranscript.setState(
      withBlockChanges((state: TranscriptState) => {
        const list = state.asks[targetSession] ?? [];
        if (!list.some((item) => item.request_id === params.request_id)) {
          state.asks[targetSession] = [...list, params];
        }
      }),
    );
    notifyBackground(
      targetSession,
      t("notify.ask"),
      params.questions[0]?.question ?? "",
      "waiting:ask",
    );
  }
}

function removeResolvedInteraction(interactionId: string): void {
  const meta = interactionById.get(interactionId);
  if (!meta) return;
  if (meta.kind === "permission") dropLocalPermission(meta.sessionId, meta.requestId);
  else dropLocalAsk(meta.sessionId, meta.requestId);
}

subscribeSessionUpdate((params: SessionUpdateParams) => {
  const { session_id: sessionId, update } = params;
  // Agent 或手动命令执行 bash/execute/子代理/后台任务后可能已切换分支，立即失效并重查。
  if (mayChangeGitBranch(update)) {
    invalidateGitBranch(sessionCwd(sessionId));
  }
  if (update.type === "swarm_activity_changed") {
    // 瞬时活动增量由 Swarm 看板 `useBoard` 原地修补，避免冲刷流式缓冲或触发整棵 transcript Immer 拷贝。
    return;
  }
  if (update.type === "assistant_delta" && update.delta.type !== "usage") {
    if (!useTranscript.getState().bySession[sessionId]) return;
    const previous = pendingUpdates.findLast((entry) => entry.params.session_id === sessionId);
    const prior = previous?.params.update;
    if (
      prior?.type === "assistant_delta" &&
      prior.prompt_id === update.prompt_id &&
      prior.block_id === update.block_id &&
      prior.delta.type === update.delta.type
    ) {
      prior.delta.delta += update.delta.delta;
    } else {
      // 通道切换决定思考耗时和正文顺序，不得与下一段串接。
      if (previous) flushDeltas();
      pendingUpdates.push({
        params: { ...params, update: { ...update, delta: { ...update.delta } } },
        at: Date.now(),
      });
    }
    pendingChars += update.delta.delta.length;
    if (pendingChars >= 64 * 1024 || pendingUpdates.length >= MAX_BATCHED_UPDATES) flushDeltas();
    else if (deltaTimer === undefined) deltaTimer = setTimeout(flushDeltas, deltaFlushIntervalMs());
    return;
  }
  if (update.type === "tool_preview") {
    if (!useTranscript.getState().bySession[sessionId]) return;
    const lastForSession = pendingUpdates.findLast(
      (entry) => entry.params.session_id === sessionId,
    );
    if (lastForSession?.params.update.type === "assistant_delta") flushDeltas();
    const existingIndex = pendingUpdates.findLastIndex(
      (entry) =>
        entry.params.session_id === sessionId &&
        entry.params.update.type === "tool_preview" &&
        entry.params.update.preview_id === update.preview_id,
    );
    if (existingIndex >= 0) {
      // 同帧/失焦窗口内同一预览块仅保留最新快照，直接覆盖旧帧消除重复重绘。
      pendingUpdates[existingIndex] = { params, at: Date.now() };
    } else {
      pendingUpdates.push({ params, at: Date.now() });
    }
    if (pendingUpdates.length >= MAX_BATCHED_UPDATES) flushDeltas();
    else if (deltaTimer === undefined) deltaTimer = setTimeout(flushDeltas, deltaFlushIntervalMs());
    return;
  }
  if (isBatchedNestedUpdate(update)) {
    if (!useTranscript.getState().bySession[sessionId]) return;
    const lastForSession = pendingUpdates.findLast(
      (entry) => entry.params.session_id === sessionId,
    );
    if (lastForSession?.params.update.type === "assistant_delta") flushDeltas();
    pendingUpdates.push({ params, at: Date.now() });
    if (pendingUpdates.length >= MAX_BATCHED_UPDATES) flushDeltas();
    else if (deltaTimer === undefined) deltaTimer = setTimeout(flushDeltas, deltaFlushIntervalMs());
    return;
  }
  flushDeltas();

  if (update.type === "interaction_requested") {
    enqueueInteraction(update.interaction);
    return;
  }
  if (update.type === "interaction_resolved") {
    removeResolvedInteraction(update.interaction_id);
    return;
  }
  if (update.type === "btw_event") return;
  if (update.type === "swarm_changed" && sessionId === update.summary.root_id) {
    const previous = useTranscript.getState().bySession[sessionId]?.swarm;
    if (update.summary.phase === "pending" && previous?.phase !== "pending") {
      usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false });
    }
  }

  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      if (update.type === "prompt_started" || update.type === "operation_started") {
        state.activity[sessionId] = { running: true };
      }
      if (
        update.type === "prompt_finished" ||
        update.type === "operation_finished" ||
        update.type === "session_unloaded"
      ) {
        delete state.activity[sessionId];
      }
      const view = state.bySession[sessionId];
      if (view) applyUpdate(view, update);
    }),
  );

  if (update.type === "title_changed") {
    useSessions.getState().patchTitle(sessionId, update.title);
  }
  if (update.type === "worktree_changed") {
    const view = useTranscript.getState().bySession[sessionId];
    if (view) {
      useSessions.getState().patch({ ...view.info });
    }
  }
  if (update.type === "plan_submitted" || update.type === "plan_updated") {
    if (update.type === "plan_submitted" && update.plan.status === "submitted") {
      useSessionMeta.getState().clearDismissedAlerts(sessionId, { plan: true });
    }
    const view = useTranscript.getState().bySession[sessionId];
    if (view) {
      useSessions
        .getState()
        .patchPendingPlans(
          sessionId,
          view.plans.filter((plan) => plan.status === "submitted").length,
        );
    } else {
      void useSessions
        .getState()
        .refresh()
        .catch(() => undefined);
    }
  }
  if (update.type === "prompt_started") {
    const view = useTranscript.getState().bySession[sessionId];
    if (view && !view.info.parent_session_id && sessionId !== "draft-session") {
      const sessions = useSessions.getState();
      if (!sessions.extra[sessionId] && !sessions.list.some((item) => item.id === sessionId)) {
        sessions.upsert({
          ...view.info,
          updated_at_ms: Math.max(view.info.updated_at_ms, update.at_ms),
        });
      }
    }
    useSessionMeta.getState().markRead(sessionId);
  } else if (update.type === "prompt_finished" && shouldMarkUnread(sessionId)) {
    useSessionMeta.getState().markUnread(sessionId);
  }
  if (update.type === "agent_status_changed") {
    const view = useTranscript.getState().bySession[sessionId];
    if (view && !view.agents[update.agent_id]) {
      void refreshAgents(sessionId).catch(() => undefined);
    }
    if (
      readOnlyReloader &&
      (update.status === "completed" ||
        update.status === "stopped" ||
        update.status === "failed" ||
        update.status === "idle")
    ) {
      const childView = useTranscript.getState().bySession[update.agent_id];
      if (childView && !childView.running && childView.live === null) {
        void readOnlyReloader(update.agent_id).catch(() => undefined);
      }
    }
  }
  // PTC 嵌套子调用在父 execute 结束前不改变模型上下文，避免每完成一个子调用就轮询 session/context。
  const isNestedToolFinish = update.type === "tool_finished" && Boolean(update.parent_tool_call_id);
  if (
    !isNestedToolFinish &&
    (CONTEXT_EVENTS.has(update.type) ||
      (update.type === "assistant_delta" && update.delta.type === "usage"))
  ) {
    scheduleContextRefresh(sessionId);
  }
});

/** 改变上下文组成或窗口的会话事件：每次模型请求结束（usage）、消息与工具结果写入、压缩、回退、模式与模型切换。 */
const CONTEXT_EVENTS = new Set<SessionUpdate["type"]>([
  "prompt_started",
  "steering_applied",
  "tool_finished",
  "prompt_finished",
  "prompt_rewound",
  "context_compacted",
  "model_changed",
  "engine_changed",
  "plan_mode_changed",
  "grill_changed",
  "permission_changed",
  "autonomy_changed",
]);

/** 每个会话最多一个在途读取；期间再有事件只记一次，读完补读最新值，连续工具结果不会堆积请求。 */
const contextReads = new Map<string, { again: boolean }>();

function scheduleContextRefresh(sessionId: string): void {
  const pending = contextReads.get(sessionId);
  if (pending) {
    pending.again = true;
    return;
  }
  const state = { again: false };
  contextReads.set(sessionId, state);
  void refreshContext(sessionId)
    .catch(() => undefined)
    .finally(() => {
      contextReads.delete(sessionId);
      if (state.again) scheduleContextRefresh(sessionId);
    });
}

/** 只重读上下文占用（圆环与简略上下文窗口）；视图已关闭时不发请求，读不到保留旧值。 */
export async function refreshContext(sessionId: string): Promise<void> {
  const signal = viewReadSignal(sessionId);
  if (!signal) return;
  const context = await rpc.call<ContextUsageResult>("session/context", { session_id: sessionId });
  if (signal.aborted) return;
  useTranscript.getState().mutate(sessionId, (view) => {
    view.context = context;
  });
}

export async function refreshAgents(sessionId: string): Promise<void> {
  if (sessionId === "draft-session") return;
  const signal = viewReadSignal(sessionId);
  if (!signal) return;
  const result = await rpc.call<AgentListResult>("agent/list", { session_id: sessionId });
  if (signal.aborted) return;
  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      const view = state.bySession[sessionId];
      if (!view) return;
      // 仅保留当前会话的直接子代理，避免子代理会话混入平级兄弟。
      const next: typeof view.agents = {};
      for (const agent of result.agents) {
        if (agent.parent_id !== sessionId) continue;
        const existing = view.agents[agent.id];
        next[agent.id] =
          existing && existing.updated_at_ms > agent.updated_at_ms ? existing : agent;
      }
      view.agents = next;
    }),
  );
}

export async function refreshJobs(sessionId: string): Promise<void> {
  const signal = viewReadSignal(sessionId);
  if (!signal) return;
  // tail_lines 让服务端顺带回传未结束任务的输出，省掉逐 job 的 job/output。
  const result = await rpc.call<JobListResult>("job/list", {
    session_id: sessionId,
    tail_lines: 20,
  });
  if (signal.aborted) return;
  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      const view = state.bySession[sessionId];
      if (!view) return;
      syncJobsSnapshot(view, result.jobs, result.outputs);
    }),
  );
}

// ---------- Core 托管交互结算 ----------

function dropLocalPermission(sessionId: string, requestId: string): void {
  untrackByRequestId(requestId);
  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      const list = state.permissions[sessionId];
      if (list) state.permissions[sessionId] = list.filter((item) => item.request_id !== requestId);
    }),
  );
}

function dropLocalAsk(sessionId: string, requestId: string): void {
  untrackByRequestId(requestId);
  const list = useTranscript.getState().asks[sessionId];
  const index = list?.findIndex((item) => item.request_id === requestId) ?? -1;
  if (index < 0) return;
  useTranscript.setState(
    withBlockChanges((state: TranscriptState) => {
      state.asks[sessionId].splice(index, 1);
    }),
  );
  cleanupAskSession(list[index]);
}

/** 回选一个权限选项并向 Core 提交 `session/interaction_reply`。 */
export function resolvePermission(sessionId: string, requestId: string, optionId: string): void {
  const meta = interactionByRequestId.get(requestId);
  if (!meta) {
    dropLocalPermission(sessionId, requestId);
    return;
  }
  const resolution = optionId
    ? {
        status: "answered" as const,
        answer: { kind: "permission" as const, result: { option_id: optionId } },
      }
    : { status: "dismissed" as const };
  void rpc
    .call<SessionInteractionReplyResult>("session/interaction_reply", {
      session_id: meta.sessionId,
      interaction_id: meta.interactionId,
      operation_id: meta.operationId,
      resolution,
    })
    .then(() => {
      dropLocalPermission(meta.sessionId, requestId);
    })
    .catch((error: unknown) => {
      if (error instanceof RpcError && error.code === ErrorCode.ConnectionClosed) {
        toast.error(error.message);
        return;
      }
      toast.error(error instanceof Error ? error.message : String(error));
    });
}

/** 回复成功或收到结算通知才移除提问；失败时保留作答供重试。 */
export async function resolveAsk(
  sessionId: string,
  requestId: string,
  result: AskResult,
): Promise<boolean> {
  const ask = useAsk.getState();
  if (ask.byRequest[requestId]?.submitting) return false;
  const meta = interactionByRequestId.get(requestId);
  if (!meta) {
    dropLocalAsk(sessionId, requestId);
    return true;
  }
  ask.setSubmitting(requestId, true);
  const resolution =
    result.answers.length > 0
      ? { status: "answered" as const, answer: { kind: "ask" as const, result } }
      : { status: "dismissed" as const };
  try {
    const reply = await rpc.call<SessionInteractionReplyResult>("session/interaction_reply", {
      session_id: meta.sessionId,
      interaction_id: meta.interactionId,
      operation_id: meta.operationId,
      resolution,
    });
    dropLocalAsk(meta.sessionId, requestId);
    return reply.settled;
  } catch (error) {
    // 结算通知可能早于 RPC 返回，不能为已移除的问题重新创建状态。
    if (useAsk.getState().byRequest[requestId]?.submitting) {
      ask.setSubmitting(requestId, false);
      toast.error(error instanceof Error ? error.message : String(error));
    }
    return false;
  }
}

/** 需要用户处理的会话数（权限 + 提问 + 待审计划），供收件箱与侧栏标记。 */
export function attentionCount(
  state: TranscriptState,
  sessionId: string,
  listedPendingPlans = 0,
  statusSummary?: SessionStatusSummary,
): number {
  const meta = state.metaBySession[sessionId];
  const plans = meta
    ? meta.plans.filter((plan) => plan.status === "submitted").length
    : (statusSummary?.pending_plans ?? listedPendingPlans);
  const localInteractions =
    (state.permissions[sessionId]?.length ?? 0) + (state.asks[sessionId]?.length ?? 0);
  const interactions = meta
    ? localInteractions
    : Math.max(localInteractions, statusSummary?.pending_interactions ?? 0);
  return interactions + plans;
}
