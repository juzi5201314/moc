// 会话生命周期：attach（写租约 → 只读降级 + 同游标原子快照）、分页、关闭、新建、删除、重命名、回退、重连。
//
// 打开与重连均经 `session/attach` 建立带 `(subscription_id, epoch, seq)` 的订阅并原子恢复
// 历史页、运行中主操作、待决交互、btw、jobs、子代理与全局 skills/compact 快照；
// 断线时仅标记待重同步，保持当前运行状态等待重连恢复。

import { toast } from "sonner";
import { peekMermaid, renderMermaid } from "@/components/ai-elements/mermaid-render";
import { resolveUiFontStack } from "@/lib/fonts";
import { TURNS_PER_PAGE } from "@/lib/history-window";
import { t, useI18n } from "@/lib/i18n";
import { randomId } from "@/lib/random-id";
import { dropSessionRefInspect } from "@/lib/ref-inspect";
import { routeOf } from "@/lib/route";
import { setAlertOpenSessionHandler } from "@/lib/session-notify";
import {
  attachEntryIds,
  entriesToBlocks,
  historyDiffs,
  hydrateLastOutcome,
  hydrateLiveOperation,
  indexUserImages,
  invalidateActiveToolIndex,
  isCompacting,
  joinHistoryPages,
  messageImageNumbers,
  messageImages,
  messageText,
  reusedBlockIds,
  type SkillsCompactNoteData,
  setRecoverableWork,
  startsHistoryTurn,
  syncJobsSnapshot,
  type ToolBlock,
} from "@/lib/transcript-model";
import { archiveNotes, findNote, restoreNotes } from "@/lib/transcript-notes";
import { isDocumentDark } from "@/lib/use-dark";
import { clientListeners, rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import {
  type HistoryPageParams,
  loadHistoryPage,
  resolveSessionSnapshot,
} from "@/protocol/history";
import type {
  CompactResult,
  ContextUsageResult,
  GrillIntensity,
  PlanInfo,
  PluginListResult,
  SessionAttachMode,
  SessionAttachResult,
  SessionAutonomy,
  SessionEngine,
  SessionForkResult,
  SessionInfo,
  SessionLoadPageResult,
  SessionLoadResult,
  SessionNewWorktreeSpec,
  SessionPermission,
  SessionSetModelResult,
  SessionShakeMediaResult,
  SessionSnapshot,
  SkillsCompactAction,
  SkillsCompactResult,
  SkillsCompactSnapshot,
  WorktreeDeleteAction,
} from "@/protocol/types";
import { useBtw } from "./btw";
import { useComposer } from "./composer";
import { useConnection } from "./connection";
import { askCloseSessionFiles, dropSessionFiles, saveSessionFiles } from "./files";
import { useUploadedFonts } from "./fonts";
import { historyTurnPageTarget, historyWorkTarget, readHistoryView } from "./history-view";
import { useMcp } from "./mcp";
import { usePanel } from "./panel";
import { invalidatePermissions, permissionOptions, requireAvailable } from "./permissions";
import { discardPersonal } from "./personal-browser";
import { dropSessionPlanDrafts } from "./plan-review";
import { usePrefs } from "./prefs";
import { attachQueue } from "./queue";
import { runSessionCleanups } from "./session-cleanup";
import { useSessionMeta } from "./session-meta";
import {
  advanceStatusEpoch,
  type DraftSession,
  type DraftWorktreeConfig,
  useSessions,
  workspaceKey,
} from "./sessions";
import {
  abortAttach,
  activeSubscriptions,
  beginAttach,
  commitAttach,
  detachSession,
  dropSubscription,
  getSubscription,
  isSessionSyncing,
  markAllDisconnected,
  setResyncHandler,
  subscribeSessionUpdate,
} from "./subscriptions";
import { useTabs } from "./tabs";
import { resetThreadWindows } from "./thread-scroll";
import {
  discardPendingDeltas,
  flushDeltas,
  hydratePendingInteractions,
  setReadOnlyReloader,
  useTranscript,
} from "./transcript";
import { clearSubagentFocus, requestComposerFocus, useUi } from "./ui";
import { cancelViewReads, startViewReads, viewReadSignal } from "./view-reads";

const PAGE_SIZE = 80;
// 首屏保持轻量；上翻使用 Core 允许的最大条数，仍受预览页 512 KiB 预算约束。
const OLDER_PAGE_SIZE = 128;
const MAX_MESSAGE_BYTES = 65536;
const ATTACH_BUSY_BACKOFF_MS = [200, 400, 800, 1600];
/** 前端内存保留的已加载非活跃会话转写上限，切回时按需重新 attach 恢复。 */
const MAX_CACHED_TRANSCRIPTS = 6;
/** 切入新会话前并行预取的工作段页上限（贴底首屏优先末尾页，避免超长轮次阻塞）。 */
const MAX_PRELOAD_WORK_PAGES = 4;
/** 切入新会话前预渲染末尾 Mermaid 图的数量与等待上限（超时不阻塞切换，后台继续写缓存）。 */
const MAX_PRELOAD_MERMAID = 3;
const MERMAID_PRELOAD_TIMEOUT_MS = 180;
const SHORT_TAIL_MAX_ENTRIES = 8;
const SHORT_TAIL_MAX_CHARS = 1600;
const MERMAID_FENCE_RE = /^[ \t]*(`{3,}|~{3,})[ \t]*mermaid[ \t]*\n([\s\S]*?)\n[ \t]*\1[ \t]*$/gm;
const sessionTouchOrder = new Map<string, number>();
let sessionTouchSeq = 0;

function touchCachedSession(sessionId: string): void {
  if (!sessionId || sessionId === "draft-session") return;
  sessionTouchOrder.delete(sessionId);
  sessionTouchOrder.set(sessionId, ++sessionTouchSeq);
}

/** 释放指定会话在前端各 store 中的全部附属状态（用于主动关闭或删除会话）。 */
function dropAuxiliarySessionStores(sessionId: string): void {
  discardPersonal(sessionId);
  sessionTouchOrder.delete(sessionId);
  dropSessionPlanDrafts(sessionId);
  useBtw.getState().dropSession(sessionId);
  useComposer.getState().dropSession(sessionId);
  dropSessionRefInspect(sessionId);
  runSessionCleanups(sessionId);
}

/** 淘汰超出上限的最久未访问非活跃会话转写与读取控制器（保留草稿与面板布局，切回可无损重载）。 */
function evictStaleTranscripts(keepSessionId: string, previousSessionId?: string | null): void {
  const transcript = useTranscript.getState();
  const active = useTabs.getState().active;
  const focused = new Set<string>();
  for (const stack of Object.values(useUi.getState().focusedAgents)) {
    for (const id of stack) focused.add(id);
  }
  const candidates: string[] = [];
  for (const id of Object.keys(transcript.bySession)) {
    if (
      id === "draft-session" ||
      id === keepSessionId ||
      id === previousSessionId ||
      id === active ||
      focused.has(id)
    ) {
      continue;
    }
    const view = transcript.bySession[id];
    if (!view || view.running) continue;
    if (getSubscription(id)?.subscriptionId) continue;
    candidates.push(id);
  }
  const totalLoaded = Object.keys(transcript.bySession).filter(
    (id) => id !== "draft-session",
  ).length;
  const excess = totalLoaded - MAX_CACHED_TRANSCRIPTS;
  if (excess <= 0 || candidates.length === 0) return;
  candidates.sort((a, b) => (sessionTouchOrder.get(a) ?? 0) - (sessionTouchOrder.get(b) ?? 0));
  for (const victim of candidates.slice(0, excess)) {
    sessionTouchOrder.delete(victim);
    cancelViewReads(victim);
    dropSessionRefInspect(victim);
    useTranscript.getState().drop(victim);
  }
}

/** 已在加载/重同步中的会话：防止重复点击并发两次 attach。 */
const opening = new Map<string, { signal: AbortSignal; task: Promise<void> }>();
const closing = new Map<string, Promise<void>>();
/** 仅由审查进度临时打开的只读会话，正文和面板共用一份订阅。 */
const reviewObservers = new Map<string, number>();
/** 最近发起的 skills/compact note 索引：`operation_id -> { sessionId, noteId }`。 */
const skillsNoteByOp = new Map<string, { sessionId: string; noteId: string }>();
let pendingLocalSkillsNote: { sessionId: string; noteId: string } | null = null;

/** `readOnly`：强制只读打开（子代理会话不抢父进程的写租约）；`notify`：失败时弹错误提示（默认开启）。 */
export type OpenOptions = { activate?: boolean; readOnly?: boolean; notify?: boolean };

function sleepAbortable(ms: number, signal: AbortSignal): Promise<void> {
  if (signal.aborted)
    return Promise.reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      window.clearTimeout(timer);
      reject(signal.reason ?? new DOMException("Aborted", "AbortError"));
    };
    const timer = window.setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/** 后台会话无需前端在线，Core 仍负责派发已确认队列。 */
export function detachInactiveSession(sessionId: string): void {
  if (useTabs.getState().active === sessionId) return;
  if (useComposer.getState().pending[sessionId]?.some((item) => item.kind === "steer")) return;
  const view = useTranscript.getState().bySession[sessionId];
  if (view && !view.info.parent_session_id) detachSession(sessionId);
}

/** 打开会话：加入标签并 attach；已有效订阅且未失步的只切换。若此前有未提交的空白新会话，自动丢弃。 */
export function openSession(sessionId: string, options: OpenOptions = {}): Promise<void> {
  reviewObservers.delete(sessionId);
  if (sessionId !== "draft-session") {
    discardPersonal("draft-session");
    useSessions.getState().setDraftSession(null);
    useTranscript.getState().drop("draft-session");
    useTabs.getState().close("draft-session");
  }
  const previousActive = useTabs.getState().active;
  const activate = options.activate ?? true;
  if (activate) clearSubagentFocus(sessionId);
  useTabs.getState().add(sessionId, activate);
  if (
    activate &&
    sessionId !== "draft-session" &&
    (typeof window === "undefined" || routeOf(window.location.pathname) === "agent")
  ) {
    useSessionMeta.getState().markRead(sessionId);
  }
  if (activate && previousActive && previousActive !== "draft-session") {
    detachInactiveSession(previousActive);
  }
  touchCachedSession(sessionId);
  if (activate && sessionId !== "draft-session") {
    evictStaleTranscripts(sessionId, previousActive);
  }
  const pendingClose = closing.get(sessionId);
  if (pendingClose) {
    return pendingClose.then(() => {
      if (useTabs.getState().open.includes(sessionId)) return openSession(sessionId, options);
    });
  }
  const sub = getSubscription(sessionId);
  if (
    useTranscript.getState().bySession[sessionId] &&
    sub?.subscriptionId &&
    !isSessionSyncing(sessionId)
  ) {
    return Promise.resolve();
  }
  const existing = opening.get(sessionId);
  if (existing) {
    if (!existing.signal.aborted) return existing.task;
    return existing.task
      .catch(() => undefined)
      .then(() => {
        if (useTabs.getState().open.includes(sessionId)) return openSession(sessionId, options);
      });
  }
  const signal = startViewReads(sessionId);
  const task = loadSession(
    sessionId,
    options.readOnly ?? false,
    options.notify ?? true,
    signal,
    false,
  ).finally(() => opening.delete(sessionId));
  opening.set(sessionId, { signal, task });
  return task;
}

/** 仅按只读 `observe` 模式 attach 会话（不切换主舞台标签，供侧栏子代理标签使用）。 */
export function loadReadOnlySession(sessionId: string): Promise<void> {
  // 用户打开子代理后，订阅不再随审查进度行卸载。
  reviewObservers.delete(sessionId);
  return attachReadOnlySession(sessionId);
}

export function watchReviewAgent(sessionId: string) {
  const count = reviewObservers.get(sessionId);
  if (count === undefined && getSubscription(sessionId)) return;
  reviewObservers.set(sessionId, (count ?? 0) + 1);
  if (!count) void attachReadOnlySession(sessionId).catch(() => undefined);
  return () => {
    void releaseReviewAgent(sessionId);
  };
}

async function releaseReviewAgent(sessionId: string) {
  // 包括审查者收尾触发的重同步，避免迟到的快照重新挂上已结束的审查。
  await opening.get(sessionId)?.task.catch(() => undefined);
  const count = reviewObservers.get(sessionId);
  if (!count) return;
  if (count > 1) {
    reviewObservers.set(sessionId, count - 1);
    return;
  }
  reviewObservers.delete(sessionId);
  detachSession(sessionId);
  dropAuxiliarySessionStores(sessionId);
  useTranscript.getState().drop(sessionId);
}

function attachReadOnlySession(sessionId: string): Promise<void> {
  const sub = getSubscription(sessionId);
  if (
    useTranscript.getState().bySession[sessionId] &&
    sub?.subscriptionId &&
    !isSessionSyncing(sessionId)
  ) {
    return Promise.resolve();
  }
  const existing = opening.get(sessionId);
  if (existing && !existing.signal.aborted) return existing.task;
  const signal = startViewReads(sessionId);
  const task = loadSession(sessionId, true, false, signal, false).finally(() =>
    opening.delete(sessionId),
  );
  opening.set(sessionId, { signal, task });
  return task;
}

/** 原地重新 attach 同步指定会话（用于重连、lag、seq 缺口、history_reset）。 */
export function resyncSession(sessionId: string): Promise<void> {
  if (!sessionId || sessionId === "draft-session") return Promise.resolve();
  const conn = useConnection.getState();
  if (conn.everOnline && conn.status !== "online") return Promise.resolve();
  const existing = opening.get(sessionId);
  if (existing && !existing.signal.aborted) return existing.task;
  const view = useTranscript.getState().bySession[sessionId];
  const known = useSessions.getState().list.find((item) => item.id === sessionId);
  const isChild = Boolean(view?.info.parent_session_id || known?.parent_session_id);
  const requestedReadOnly = isChild || (getSubscription(sessionId)?.mode === "observe" && !view);
  cancelViewReads(sessionId);
  const signal = startViewReads(sessionId);
  const task = loadSession(sessionId, requestedReadOnly, false, signal, true).finally(() =>
    opening.delete(sessionId),
  );
  opening.set(sessionId, { signal, task });
  return task;
}

setResyncHandler((sessionId) => {
  void resyncSession(sessionId).catch(() => undefined);
});

setAlertOpenSessionHandler((sessionId) => {
  void openSession(sessionId).catch(() => undefined);
});

async function callAttachWithBackoff(
  params: Record<string, unknown>,
  signal: AbortSignal,
): Promise<SessionAttachResult> {
  for (let attempt = 0; ; attempt += 1) {
    signal.throwIfAborted();
    try {
      return await rpc.call<SessionAttachResult>("session/attach", params);
    } catch (error) {
      signal.throwIfAborted();
      const isBusy = error instanceof RpcError && error.code === ErrorCode.SessionBusy;
      if (!isBusy || attempt >= ATTACH_BUSY_BACKOFF_MS.length) throw error;
      await sleepAbortable(ATTACH_BUSY_BACKOFF_MS[attempt], signal);
    }
  }
}

/** 首条回复可能自带前置工作段，分页游标必须跨过整段。 */
function historyCursor(page: SessionLoadPageResult): string | undefined {
  const first = page.entries[0]?.id;
  return first && (page.chat?.folded_work?.[first]?.first_id ?? first);
}

function historyWindow(page: SessionLoadPageResult) {
  const count = page.chat?.earlier_turns;
  const beforeId = page.partial_user?.id ?? historyCursor(page);
  if (!count || !beforeId) return undefined;
  const outline = page.chat?.earlier_outline;
  return outline?.length ? { beforeId, count, outline } : { beforeId, count };
}

function applySnapshotToStores(
  sessionId: string,
  snapshot: SessionSnapshot,
  extraPlanPages: PlanInfo[][],
  { epoch, seq }: SessionAttachResult,
): void {
  flushDeltas();
  discardPendingDeltas(sessionId);
  const page = snapshot.history;
  const allPlans = [...extraPlanPages, page?.plans ?? []].flat();
  const first = page ? historyCursor(page) : undefined;
  const last = page?.entries.at(-1)?.id;
  const historySnapshot = page?.has_more && first && last ? { epoch, seq, first, last } : undefined;

  const store = useTranscript.getState();
  store.ensureView(snapshot.session);
  let staleRows = false;
  store.mutate(sessionId, (view) => {
    // 切回未变化的空闲会话时，避免用首屏覆盖已前插的旧页。运行态仍按新快照重建。
    const cached = view.historySnapshot;
    const keepHistory =
      historySnapshot &&
      !snapshot.active_operation &&
      !view.running &&
      (view.historyWindow || view.beforeEntryId !== first) &&
      cached?.epoch === epoch &&
      cached.seq === seq &&
      cached.first === first &&
      cached.last === last;
    const previous = page && !keepHistory ? view.blocks : undefined;
    view.info = snapshot.session;
    view.readOnly = snapshot.read_only;
    view.holder = snapshot.read_only ? (snapshot.session.lock ?? null) : null;
    if (page) {
      view.historySnapshot = historySnapshot;
      view.loadingOlder = false;
      if (!keepHistory) {
        const partial = page.partial_user;
        view.partialUserId = partial?.id;
        view.blocks = entriesToBlocks(
          partial ? [partial, ...page.entries] : page.entries,
          page.child_calls ?? [],
          "p0-",
          page.chat ?? undefined,
        );
        view.userImageCount = page.user_image_count ?? 0;
        view.userImages = undefined;
        indexUserImages(view, view.blocks);
        view.diffs = historyDiffs(view.blocks, page.chat?.earlier_changes);
        view.olderFailed = false;
        view.historyWindow = historyWindow(page);
        view.hasMore = page.has_more && (!!partial || !view.historyWindow);
        view.beforeEntryId = first;
      }
      view.todos = page.todos ?? [];
      view.plans = allPlans;
      view.goal = page.goal ?? null;
    }
    view.grillDecisions = snapshot.grill_decisions ?? page?.grill_decisions ?? [];
    view.planSubmitted = Boolean(snapshot.session.pending_plans && !snapshot.active_operation);
    view.planReviews = snapshot.plan_reviews ?? [];
    syncJobsSnapshot(view, snapshot.jobs ?? [], snapshot.job_outputs ?? {});
    view.swarm = snapshot.swarm ?? null;
    view.boost = snapshot.boost ?? null;
    view.turbo = snapshot.turbo ?? null;
    view.boostDismissed = false;
    view.fusionPending = Boolean(snapshot.fusion_pending);
    const nextAgents: typeof view.agents = {};
    for (const agent of snapshot.agents ?? []) {
      if (agent.parent_id !== sessionId) continue;
      nextAgents[agent.id] = agent;
    }
    view.agents = nextAgents;
    setRecoverableWork(view, snapshot.active_operation ? null : (snapshot.recoverable ?? null));
    hydrateLiveOperation(view, snapshot.active_operation);
    view.mainOperationId =
      snapshot.main_operation_id ?? snapshot.active_operation?.operation_id ?? null;
    view.submittingEntryId = snapshot.queue?.submitting_entry_id;
    if (!snapshot.active_operation) {
      hydrateLastOutcome(view, snapshot.last_outcome);
    }
    if (previous) {
      restoreNotes(view, previous);
      invalidateActiveToolIndex(view);
      staleRows = reusedBlockIds(previous, view.blocks);
    }
    if (snapshot.context_usage) {
      view.context = snapshot.context_usage;
    }
    if (snapshot.plugins) {
      view.plugins = snapshot.plugins;
      const failed = snapshot.plugins.find((plugin) => plugin.error);
      view.pluginNotice = failed
        ? { plugin: failed.name, code: "E_PLUGIN_DISABLED", message: failed.error ?? "" }
        : null;
    }
  });
  if (snapshot.mcp_status) {
    useMcp.getState().adopt(snapshot.mcp_status, snapshot.session.cwd);
  }
  if (snapshot.swarm?.phase === "pending" && snapshot.swarm.root_id === sessionId) {
    usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false });
  }
  // 行的展开态与行高按块 ID 记忆，位置型 ID 内容变化后需重置缓存。
  if (staleRows) resetThreadWindows(sessionId);

  useTranscript.setState((state) => {
    const running = Boolean(snapshot.active_operation);
    if (running) {
      return { activity: { ...state.activity, [sessionId]: { running: true } } };
    }
    if (!state.activity[sessionId]) return state;
    const { [sessionId]: _, ...rest } = state.activity;
    return { activity: rest };
  });

  hydratePendingInteractions(sessionId, snapshot.pending_interactions ?? []);
  attachQueue(sessionId, snapshot.read_only ? null : snapshot.queue);
  useBtw.getState().hydrate(sessionId, snapshot.btw_turns ?? []);
  if (snapshot.skills_compact) {
    applySkillsSnapshot(snapshot.skills_compact);
  }

  if (!snapshot.session.parent_session_id) {
    const hasEntries = Boolean(page && (page.entries.length > 0 || page.has_more));
    if (hasEntries || snapshot.active_operation) {
      useSessions.getState().upsert(snapshot.session, Boolean(snapshot.active_operation));
    } else {
      useSessions.getState().remove(sessionId);
    }
  }
}

function hasBundledSideData(snapshot: SessionSnapshot): boolean {
  return (
    snapshot.context_usage !== undefined ||
    snapshot.plugins !== undefined ||
    snapshot.mcp_status !== undefined
  );
}

/** 快照提交后在后台补齐更早的 Plan 页，避免阻塞首屏渲染。 */
async function backfillOlderPlans(
  sessionId: string,
  initialBefore: number,
  signal: AbortSignal,
): Promise<void> {
  const olderPlanPages: PlanInfo[][] = [];
  let plansBefore: number | null | undefined = initialBefore;
  try {
    while (plansBefore != null) {
      signal.throwIfAborted();
      const older = await loadHistoryPage(
        rpc,
        {
          session_id: sessionId,
          max_entries: 0,
          redo_page: { max_entries: 0 },
          plan_page: { before: plansBefore, max_entries: 32 },
        },
        signal,
      );
      olderPlanPages.push(older.plans ?? []);
      plansBefore = older.plans_before;
    }
  } catch {
    return;
  }
  if (signal.aborted) return;
  olderPlanPages.reverse();
  const olderPlans = olderPlanPages.flat();
  if (olderPlans.length === 0) return;
  useTranscript.getState().mutate(sessionId, (view) => {
    const existingIds = new Set(view.plans.map((plan) => plan.plan_id));
    const prefix = olderPlans.filter((plan) => !existingIds.has(plan.plan_id));
    if (prefix.length > 0) {
      view.plans = [...prefix, ...view.plans];
    }
  });
}

function isSessionForeground(sessionId: string): boolean {
  const active = useTabs.getState().active;
  if (active === sessionId) return true;
  if (!active) return false;
  return useUi.getState().focusedAgents[active]?.at(-1) === sessionId;
}

/** 提取静态文本中的闭合 Mermaid 围栏源码（与 Streamdown 传给 MermaidBlock 的 code 精确一致）。 */
function extractMermaidBlocks(text: string): string[] {
  if (!text.includes("mermaid")) return [];
  const normalized = text.replace(/\r\n?/g, "\n");
  const blocks: string[] = [];
  MERMAID_FENCE_RE.lastIndex = 0;
  for (
    let match = MERMAID_FENCE_RE.exec(normalized);
    match;
    match = MERMAID_FENCE_RE.exec(normalized)
  ) {
    const code = match[2];
    if (code.trim()) blocks.push(code);
  }
  return blocks;
}

/**
 * 在提交新会话快照前并行预热首屏必显的历史详情与末尾 Mermaid 图：
 * 1. 默认 `previous` 模式下最新一轮含中间正文的工作段（或 `never` 模式末两轮工作段）；
 * 2. 短尾会话在视口顶部立即可见的 `HistoryWindow` 末页；
 * 3. 末两轮助手正文里的 Mermaid 流程图（限时等待，超时不阻塞切屏）。
 * 单项预热失败绝不中断会话打开，组件挂载后仍保留原有按需读取与重试路径。
 */
async function preloadInitialSessionViews(
  sessionId: string,
  snapshot: SessionSnapshot,
  signal: AbortSignal,
): Promise<void> {
  const page = snapshot.history;
  if (!page || signal.aborted || !isSessionForeground(sessionId)) return;

  const entries = page.entries;
  const turnStarts: number[] = [];
  for (let i = 0; i < entries.length; i += 1) {
    if (startsHistoryTurn(entries[i])) turnStarts.push(i);
  }
  const lastTurnStart = turnStarts.at(-1) ?? 0;
  const tailTwoStart = turnStarts.length >= 2 ? turnStarts[turnStarts.length - 2] : 0;

  const viewTasks: Promise<unknown>[] = [];
  const folded = page.chat?.folded_work;
  const workCollapse = usePrefs.getState().workCollapse ?? "previous";
  let hasExpandedLatestWork = false;
  if (folded && workCollapse !== "all") {
    const scanFrom = workCollapse === "never" ? tailTwoStart : lastTurnStart;
    for (let i = scanFrom; i < entries.length; i += 1) {
      const work = folded[entries[i].id];
      if (!work) continue;
      if (workCollapse === "previous" && !work.has_text) continue;
      hasExpandedLatestWork = true;
      const offsets = [0, ...(work.page_starts ?? [])];
      const begin = Math.max(0, offsets.length - MAX_PRELOAD_WORK_PAGES);
      for (let idx = begin; idx < offsets.length; idx += 1) {
        viewTasks.push(
          readHistoryView(
            sessionId,
            historyWorkTarget(work, offsets[idx], offsets[idx + 1]),
            signal,
          ),
        );
      }
    }
  }

  const earlierTurns = page.chat?.earlier_turns ?? 0;
  if (
    earlierTurns > 0 &&
    !page.partial_user &&
    !hasExpandedLatestWork &&
    entries.length <= SHORT_TAIL_MAX_ENTRIES
  ) {
    let chars = 0;
    for (const entry of entries) {
      chars += messageText(entry.message).length;
      if (chars >= SHORT_TAIL_MAX_CHARS) break;
    }
    const beforeId = historyCursor(page);
    if (chars < SHORT_TAIL_MAX_CHARS && beforeId) {
      const lastPage = Math.ceil(earlierTurns / TURNS_PER_PAGE) - 1;
      viewTasks.push(
        readHistoryView(sessionId, historyTurnPageTarget(beforeId, earlierTurns, lastPage), signal),
      );
    }
  }

  let mermaidTask: Promise<void> | undefined;
  if (typeof document !== "undefined") {
    const rawCodes: string[] = [];
    for (let i = tailTwoStart; i < entries.length; i += 1) {
      const entry = entries[i];
      if (entry.message.role !== "Assistant") continue;
      const text = messageText(entry.message);
      if (text) rawCodes.push(...extractMermaidBlocks(text));
    }
    if (rawCodes.length > 0) {
      const prefs = usePrefs.getState();
      const dark = isDocumentDark();
      const uiFont = resolveUiFontStack(
        prefs.fontFamily,
        prefs.codeFontFamily,
        useUploadedFonts.getState().fonts,
        useI18n.getState().locale,
      );
      const pending = [...new Set(rawCodes)]
        .slice(-MAX_PRELOAD_MERMAID)
        .filter((code) => !peekMermaid(code, dark, uiFont));
      if (pending.length > 0) {
        const allRendered = Promise.allSettled(
          pending.map((code) => renderMermaid(code, dark, uiFont)),
        ).then(() => undefined);
        let timer: number | undefined;
        const timedOut = new Promise<void>((resolve) => {
          const onAbort = () => {
            if (timer !== undefined) window.clearTimeout(timer);
            resolve();
          };
          if (signal.aborted) {
            resolve();
            return;
          }
          signal.addEventListener("abort", onAbort, { once: true });
          timer = window.setTimeout(() => {
            signal.removeEventListener("abort", onAbort);
            resolve();
          }, MERMAID_PRELOAD_TIMEOUT_MS);
        });
        mermaidTask = Promise.race([allRendered, timedOut]).finally(() => {
          if (timer !== undefined) window.clearTimeout(timer);
        });
      }
    }
  }

  if (viewTasks.length === 0 && !mermaidTask) return;
  await Promise.all([
    viewTasks.length > 0 ? Promise.allSettled(viewTasks) : Promise.resolve(),
    mermaidTask ?? Promise.resolve(),
  ]);
}

async function loadSession(
  sessionId: string,
  requestedReadOnly: boolean,
  notify: boolean,
  signal: AbortSignal,
  isResync: boolean,
): Promise<void> {
  const known = useSessions.getState().list.find((item) => item.id === sessionId);
  const existingView = useTranscript.getState().bySession[sessionId];
  // 子代理会话只读查看，不抢父进程的写租约。
  const forceReadOnly =
    requestedReadOnly || Boolean(known?.parent_session_id || existingView?.info.parent_session_id);
  const requestedMode: SessionAttachMode = forceReadOnly ? "observe" : "control";
  const previousSubId = beginAttach(sessionId, requestedMode);
  let createdSubId: string | null = null;
  let committed = false;

  try {
    signal.throwIfAborted();
    const attachResult = await callAttachWithBackoff(
      {
        session_id: sessionId,
        mode: requestedMode,
        fallback_observe: false,
        include_history: true,
        include_side_data: true,
        max_entries: PAGE_SIZE,
        max_message_bytes: MAX_MESSAGE_BYTES,
        chat_preview: true,
        redo_page: { max_entries: 0 },
        plan_page: { max_entries: 32 },
      },
      signal,
    );
    createdSubId = attachResult.subscription_id;
    signal.throwIfAborted();

    const snapshot = await resolveSessionSnapshot(rpc, attachResult.snapshot, signal);
    signal.throwIfAborted();

    if (!isResync) {
      await preloadInitialSessionViews(sessionId, snapshot, signal);
      signal.throwIfAborted();
    }

    const status = commitAttach(sessionId, attachResult, requestedMode, () => {
      applySnapshotToStores(sessionId, snapshot, [], attachResult);
    });
    committed = true;

    if (previousSubId && previousSubId !== createdSubId) {
      void rpc
        .call("session/detach", { session_id: sessionId, subscription_id: previousSubId })
        .catch(() => undefined);
    }

    if (status === "committed") {
      if (!hasBundledSideData(snapshot)) {
        void refreshSideData(sessionId);
      }
      const plansBefore = snapshot.history?.plans_before;
      if (plansBefore != null) {
        void backfillOlderPlans(sessionId, plansBefore, signal);
      }
    }
  } catch (error) {
    if (signal.aborted) return;
    // 冷启动也走重同步。只有服务确认目标已不存在才放弃恢复，断线保留选择和已有视图。
    const missing =
      !existingView && error instanceof RpcError && error.code === ErrorCode.SessionNotFound;
    const transient =
      error instanceof RpcError &&
      (error.code === ErrorCode.ConnectionClosed || error.code === ErrorCode.ServerNotInitialized);
    if (missing || (!transient && !isResync)) {
      useTabs.getState().close(sessionId);
      if (notify) {
        toast.error(
          t("session.open_failed", {
            error: error instanceof Error ? error.message : String(error),
          }),
        );
      }
    }
    throw error;
  } finally {
    if (!committed) {
      // 取消或失败时仅 detach 新建的订阅，绝不触发 `session/unload`！
      abortAttach(sessionId, createdSubId);
      if (viewReadSignal(sessionId) === signal) cancelViewReads(sessionId);
    }
  }
}

/** 只更新发起读取的那一代视图；已关闭视图不再发起网络请求。 */
async function readViewPage(params: HistoryPageParams) {
  const signal = viewReadSignal(params.session_id);
  if (!signal) return;
  try {
    const page = await loadHistoryPage(rpc, params, signal);
    return { page, signal };
  } catch (error) {
    if (!signal.aborted) throw error;
  }
}

/** 上下文占用与插件故障提示；读不到只影响对应的小部件。 */
export async function refreshSideData(sessionId: string): Promise<void> {
  const signal = viewReadSignal(sessionId);
  if (!signal) return;
  const cwd = useTranscript.getState().bySession[sessionId]?.info.cwd;
  void useMcp
    .getState()
    .refresh({ sessionId, cwd })
    .catch(() => undefined);
  const mutate = useTranscript.getState().mutate;
  const [context, plugins] = await Promise.allSettled([
    rpc.call<ContextUsageResult>("session/context", { session_id: sessionId }),
    rpc.call<PluginListResult>("plugin/list", { session_id: sessionId }),
  ]);
  if (signal.aborted) return;
  mutate(sessionId, (view) => {
    if (context.status === "fulfilled") view.context = context.value;
    if (plugins.status === "fulfilled") {
      view.plugins = plugins.value.plugins;
      const failed = plugins.value.plugins.find((plugin) => plugin.error);
      view.pluginNotice = failed
        ? { plugin: failed.name, code: "E_PLUGIN_DISABLED", message: failed.error ?? "" }
        : null;
    }
  });
}

/** 触顶时补齐被截断的首轮。连续的折叠活动只提交一次，避免逐页重算整轮并刷新耗时与改动统计。 */
export async function loadOlder(sessionId: string, stillNearTop?: () => boolean): Promise<void> {
  const view = useTranscript.getState().bySession[sessionId];
  const signal = viewReadSignal(sessionId);
  if (!signal || !view?.hasMore || view.loadingOlder || !view.beforeEntryId) return;
  const { beforeEntryId, historySnapshot } = view;
  const head = view.blocks[0]?.kind;
  const partial = !!view.partialUserId || (head !== "user" && head !== "bash");
  const mutate = useTranscript.getState().mutate;
  mutate(sessionId, (draft) => {
    draft.loadingOlder = true;
    draft.olderFailed = false;
  });
  const pages: SessionLoadPageResult[] = [];
  const seen = new Set<string>();
  // 每次 attach 都会换一个快照对象，即使新旧首屏从同一条记录开始。
  const isCurrent = () => {
    const current = useTranscript.getState().bySession[sessionId];
    return (
      !signal.aborted &&
      current?.beforeEntryId === beforeEntryId &&
      current.historySnapshot === historySnapshot
    );
  };
  let cursor = beforeEntryId;
  try {
    do {
      seen.add(cursor);
      const result = await readViewPage({
        session_id: sessionId,
        before_entry_id: cursor,
        max_entries: OLDER_PAGE_SIZE,
        max_message_bytes: MAX_MESSAGE_BYTES,
        chat_preview: true,
        redo_page: { max_entries: 0 },
        plan_page: { max_entries: 0 },
      });
      if (!result || !isCurrent()) return;
      const { page } = result;
      const next = historyCursor(page);
      if (page.has_more && (!next || seen.has(next))) throw new Error(t("hist.gap"));
      pages.push(page);
      if (
        !partial ||
        !page.has_more ||
        !next ||
        page.chat?.earlier_turns ||
        page.entries.some(startsHistoryTurn)
      )
        break;
      cursor = next;
    } while (!stillNearTop || stillNearTop());
  } catch (error) {
    if (!isCurrent()) return;
    // 失败状态与本批已取得的内容一并提交，避免新游标先触发自动重试。
    prependHistoryPages(sessionId, pages, true);
    throw error;
  }
  prependHistoryPages(sessionId, pages, false);
}

function prependHistoryPages(sessionId: string, pages: SessionLoadPageResult[], failed: boolean) {
  const oldest = pages.at(-1);
  const tools = new Map<string, ToolBlock>();
  const older = pages
    .reverse()
    .flatMap((page) =>
      entriesToBlocks(
        page.entries,
        page.child_calls ?? [],
        `p${page.entries[0]?.id}-`,
        page.chat ?? undefined,
        tools,
      ),
    );
  useTranscript.getState().mutate(sessionId, (draft) => {
    draft.loadingOlder = false;
    draft.olderFailed = failed;
    if (!oldest) return;
    indexUserImages(draft, older);
    // mutate 已提交待处理的流式增量；只读原始数组，避免遍历时为每个旧块创建 Immer 代理。
    const { blocks, diffs, jobs, partialUserId } = useTranscript.getState().bySession[sessionId];
    const cursor = historyCursor(oldest);
    // 首屏已索引全部改动。补读只补正文，保留提问的块 ID、历史窗口和实时追加的改动。
    if (partialUserId) {
      const start =
        blocks.findIndex((block) => block.kind === "user" && block.entryId === partialUserId) + 1;
      const complete = cursor === partialUserId;
      if (complete) older.shift();
      const body = joinHistoryPages(older, blocks.slice(start), Object.values(jobs));
      draft.blocks = blocks.slice(0, start).concat(body);
      draft.hasMore = !complete;
      if (complete) draft.partialUserId = undefined;
    } else {
      draft.blocks = joinHistoryPages(older, blocks, Object.values(jobs));
      // 无轮次索引的记录仍按条目续读，跨页工具结果可能已在首屏出现。
      const changes = historyDiffs(older);
      if (changes.length) {
        const known = new Set(diffs.map((record) => record.toolCallId));
        const missing = changes.filter((record) => !known.has(record.toolCallId));
        if (missing.length) draft.diffs = missing.concat(diffs);
      }
      draft.historyWindow = historyWindow(oldest);
      draft.hasMore = oldest.has_more && !draft.historyWindow;
    }
    invalidateActiveToolIndex(draft);
    draft.beforeEntryId = cursor;
  });
}

/** 提示结束后补齐尚未拿到 entry id 的直播用户块与 `@` 附件（回退与附件预览依赖它）。 */
export async function syncEntryIds(sessionId: string): Promise<void> {
  const MAX_SYNC_PAGES = 8;
  const previous = useTranscript.getState().bySession[sessionId]?.blocks;
  // 一直保持打开的会话也要换页。每攒够两组才移动边界，避免每次发送都让历史窗口重挂。
  let turns = 0;
  const rotate = previous?.some(
    (block) => (block.kind === "user" || block.kind === "bash") && ++turns >= 8,
  );
  let beforeEntryId: string | undefined;
  for (let pageIndex = 0; pageIndex < MAX_SYNC_PAGES; pageIndex++) {
    const result = await readViewPage({
      session_id: sessionId,
      ...(beforeEntryId ? { before_entry_id: beforeEntryId } : {}),
      max_entries: 128,
      max_message_bytes: 1024,
      ...(rotate && pageIndex === 0 ? { chat_preview: true } : {}),
      redo_page: { max_entries: 0 },
      plan_page: { max_entries: 0 },
    });
    if (!result || result.signal.aborted) return;
    const { entries, has_more: hasMore } = result.page;
    if (entries.length === 0) return;
    let missingUserId = false;
    useTranscript.getState().mutate(sessionId, (view) => {
      attachEntryIds(view.blocks, entries);
      const history = rotate && pageIndex === 0 && historyWindow(result.page);
      if (
        history &&
        !view.running &&
        !view.loadingOlder &&
        useTranscript.getState().bySession[sessionId]?.blocks === previous
      ) {
        const boundary = view.blocks.findIndex(
          (block) => block.kind === "user" && block.entryId === history.beforeId,
        );
        if (boundary > 0) {
          const notes = archiveNotes(view, view.blocks.slice(0, boundary));
          view.blocks.splice(0, boundary, ...notes);
          invalidateActiveToolIndex(view);
          view.historyWindow = { ...history, previousId: view.historyWindow?.beforeId };
          view.beforeEntryId = history.beforeId;
          view.partialUserId = undefined;
          view.hasMore = false;
          view.historySnapshot = undefined;
        }
      }
      missingUserId = view.blocks.some((block) => block.kind === "user" && !block.entryId);
    });
    if (!missingUserId || !hasMore) return;
    const oldest = entries[0]?.id;
    if (!oldest || oldest === beforeEntryId) return;
    beforeEntryId = oldest;
  }
}

/** 子代理会话：状态变化时经 `session/attach` 重同步最新快照（只读）。 */
export async function reloadReadOnly(sessionId: string): Promise<void> {
  await resyncSession(sessionId);
}

setReadOnlyReloader(reloadReadOnly);

/** 只读横幅「重新获取写权限」：按 control 模式重新 attach。 */
export async function reacquire(sessionId: string): Promise<void> {
  detachSession(sessionId);
  useTranscript.getState().drop(sessionId);
  await openSession(sessionId, { notify: false });
}

/**
 * 主动关闭会话（`/close` 等显式用户命令）。
 * 草稿直接丢弃；已打开的会话只解除本视图订阅，其他端的操作不受影响。
 */
export function closeSession(sessionId: string, edits?: "save" | "discard"): Promise<void> {
  if (edits === "save") {
    return saveSessionFiles(sessionId).then((saved) => {
      // 保存期间可能又有修改，重新经过关闭检查。
      if (saved) return closeSession(sessionId);
    });
  }
  if (edits !== "discard" && askCloseSessionFiles(sessionId)) return Promise.resolve();
  useTabs.getState().close(sessionId);
  cancelViewReads(sessionId);
  const pending = closing.get(sessionId);
  if (pending) return pending;
  const task = finishClose(sessionId).finally(() => closing.delete(sessionId));
  closing.set(sessionId, task);
  return task;
}

async function finishClose(sessionId: string): Promise<void> {
  const loading = opening.get(sessionId);
  if (loading) await loading.task.catch(() => undefined);
  if (sessionId === "draft-session") {
    discardPersonal(sessionId);
    dropSessionFiles(sessionId);
    useSessions.getState().setDraftSession(null);
    useTranscript.getState().drop(sessionId);
    return;
  }
  detachSession(sessionId);
  dropAuxiliarySessionStores(sessionId);
  useTranscript.getState().drop(sessionId);
}

/** 释放写租约但保留标签（unload 后按只读保留展示）。 */
export async function releaseSession(sessionId: string): Promise<void> {
  await rpc.call("session/unload", { session_id: sessionId });
  dropSubscription(sessionId);
  useTranscript.getState().mutate(sessionId, (view) => {
    view.readOnly = true;
    view.holder = null;
  });
}

export type NewSessionOptions = {
  permission: SessionPermission;
  policyVersion: string;
  cwd?: string;
  model?: string;
  engine?: SessionEngine;
  plan?: boolean;
  grill?: GrillIntensity;
  fast?: boolean;
  worktree?: SessionNewWorktreeSpec;
};

export async function newSession(
  options: NewSessionOptions,
  draft?: DraftSession,
): Promise<SessionInfo> {
  if (!options.policyVersion) throw new Error(t("perm.refresh"));
  const info = await rpc
    .call<SessionInfo>("session/new", {
      permission: options.permission,
      policy_version: options.policyVersion,
      cwd: options.cwd,
      model: options.model,
      engine: options.engine ?? "standard",
      plan_active: options.plan ?? false,
      ...(options.plan && options.grill && options.grill !== "off" ? { grill: options.grill } : {}),
      fast_mode: options.fast ?? false,
      ...(options.worktree ? { worktree: options.worktree } : {}),
    })
    .catch((error: unknown) => {
      invalidatePermissions();
      throw error;
    });
  if (
    info.permission !== options.permission ||
    (draft && useSessions.getState().draftSession !== draft)
  ) {
    invalidatePermissions();
    throw new Error(t("perm.refresh"));
  }
  // session/new 已取写租约；立即建立 `session/attach` 订阅，保证首条消息绝不丢事件。
  useSessions.getState().upsert(info);
  const store = useTranscript.getState();
  store.ensureView(info);
  if (draft) {
    const entering = store.bySession["draft-session"]?.enteringPlan;
    if (entering !== undefined) setEnteringPlan(info.id, entering);
  }
  useTabs.getState().add(info.id);
  const signal = startViewReads(info.id);
  beginAttach(info.id, "control");
  let createdSubId: string | null = null;
  let bundledSideData = false;
  try {
    const attachResult = await rpc.call<SessionAttachResult>("session/attach", {
      session_id: info.id,
      mode: "control",
      fallback_observe: false,
      include_history: false,
      include_side_data: true,
    });
    createdSubId = attachResult.subscription_id;
    const snapshot = await resolveSessionSnapshot(rpc, attachResult.snapshot, signal);
    bundledSideData = hasBundledSideData(snapshot);
    commitAttach(info.id, attachResult, "control", () => {
      applySnapshotToStores(info.id, snapshot, [], attachResult);
    });
  } catch {
    // 兼容未 mock `session/attach` 的单元测试：保留本地视图，不影响新建返回。
    abortAttach(info.id, createdSubId);
  }
  if (!bundledSideData) {
    void refreshSideData(info.id);
  }
  return info;
}

/**
 * 新建会话：先建本地空白草稿（draft），首条提示发出时才向 core 创建真实会话；
 * 草稿离开即丢弃，不在会话列表里留下空会话。
 */
export function createQuickSession(
  targetCwd?: string,
  source: "user" | "init" = "user",
): SessionInfo {
  const activeId = useTabs.getState().active;
  const activeInfo =
    activeId && activeId !== "draft-session"
      ? useTranscript.getState().bySession[activeId]?.info
      : undefined;
  const { list } = useSessions.getState();
  const { workspaces } = usePrefs.getState();
  const config = useConnection.getState().config;
  const cwd =
    targetCwd ??
    (activeInfo ? workspaceKey(activeInfo) : undefined) ??
    workspaces[0] ??
    (list[0] ? workspaceKey(list[0]) : undefined) ??
    config?.default_workspace ??
    config?.cwd ??
    "";
  // 新会话采用 core 的最近选择，打开旧会话不会改变它。
  const model = config?.default_model;
  const fast = activeInfo?.fast_mode ?? false;

  const now = Date.now();
  const draftInfo: SessionInfo = {
    id: "draft-session",
    title: t("session.new_title"),
    cwd,
    model: model ?? "",
    engine: "standard",
    autonomy: "default",
    plan_active: false,
    grill: "off",
    fast_mode: fast,
    engine_locked: false,
    created_at_ms: now,
    updated_at_ms: now,
  };

  discardPersonal("draft-session");
  useSessions.getState().setDraftSession({
    cwd,
    engine: "standard",
    autonomy: "default",
    plan: false,
    grill: "off",
    fast,
  });
  useTranscript.getState().drop(draftInfo.id);
  useTranscript.getState().ensureView(draftInfo);
  // 自动初始化或补齐草稿目录不代表用户切回欢迎页，不能覆盖其他页面的选择。
  useTabs.getState().add(draftInfo.id, source === "user");
  requestComposerFocus();
  if (useConnection.getState().status === "online") {
    void useConnection
      .getState()
      .refreshConfig()
      .catch((error: unknown) => {
        toast.error(t("session.model_read_failed", { error: String(error) }));
      });
  }
  return draftInfo;
}

/** 草稿会话：同时改 DraftSession（发给 core 的参数）与视图上的展示信息。 */
function patchDraft(patch: Partial<DraftSession>, info: Partial<SessionInfo>): void {
  const draft = useSessions.getState().draftSession;
  if (draft) useSessions.getState().setDraftSession({ ...draft, ...patch });
  useTranscript.getState().mutate("draft-session", (view) => {
    Object.assign(view.info, info);
  });
}

function applyInfo(info: SessionInfo): void {
  useSessions.getState().patch(info);
  useTranscript.getState().mutate(info.id, (view) => {
    view.info = info;
  });
}

/** 欢迎页切换工作目录：保留模型与输入，重新查询权限，并预热新目录的 MCP 状态。 */
export function setDraftCwd(cwd: string): void {
  if (useSessions.getState().draftSession?.cwd === cwd) return;
  patchDraft({ cwd, worktree: undefined, permission: undefined }, { cwd, permission: undefined });
  invalidatePermissions();
  if (cwd) {
    void useMcp
      .getState()
      .refresh({ cwd })
      .catch(() => undefined);
  }
}

/** 欢迎页设置或清除草稿会话的「在新工作树中打开」意图。 */
export function setDraftWorktree(worktree: DraftWorktreeConfig | undefined): void {
  const draft = useSessions.getState().draftSession;
  if (!draft) return;
  useSessions.getState().setDraftSession({ ...draft, worktree });
}

/** 等待内核确认进 Plan 时保留选择器；失败则回到原来的会话状态。 */
export function setEnteringPlan(sessionId: string, grill?: GrillIntensity): void {
  useTranscript.getState().mutate(sessionId, (view) => {
    view.enteringPlan = grill;
  });
}

/** 草稿只改本地标记；带预选强度的 `/plan` 通过一次 RPC 同时进入并设档。 */
export async function togglePlanMode(
  sessionId: string,
  active: boolean,
  selectedGrill?: GrillIntensity,
  planningStrategy?: import("@/protocol/types").PlanStrategy,
): Promise<void> {
  const grill = active
    ? (selectedGrill ?? useComposer.getState().drafts[sessionId]?.planGrill ?? "off")
    : "off";
  if (sessionId === "draft-session") {
    patchDraft(
      { plan: active, grill, planningStrategy: active ? planningStrategy : undefined },
      { plan_active: active, grill },
    );
    return;
  }
  if (active) setEnteringPlan(sessionId, grill);
  try {
    if (planningStrategy) {
      applyInfo(
        await rpc.call<SessionInfo>("session/plan_mode", {
          session_id: sessionId,
          active,
          planning_strategy: planningStrategy,
        }),
      );
      if (grill !== "off") await setSessionGrill(sessionId, grill);
    } else if (active && grill !== "off") {
      await setSessionGrill(sessionId, grill, true);
    } else {
      applyInfo(
        await rpc.call<SessionInfo>("session/plan_mode", { session_id: sessionId, active }),
      );
    }
  } finally {
    if (active) setEnteringPlan(sessionId);
  }
}

/** 切换 Plan 模式下的 Grill 访谈强度（运行中与待答提问期间均可无锁热切；`enterPlan=true` 时由内核单次原子切入 Plan 并设强度）。 */
export async function setSessionGrill(
  sessionId: string,
  intensity: GrillIntensity,
  enterPlan = false,
): Promise<void> {
  if (sessionId === "draft-session") {
    const draft = useSessions.getState().draftSession;
    const planActive = intensity !== "off" ? true : Boolean(draft?.plan);
    patchDraft(
      { plan: planActive, grill: intensity },
      { plan_active: planActive, grill: intensity },
    );
    return;
  }
  applyInfo(
    await rpc.call<SessionInfo>("session/set_grill", {
      session_id: sessionId,
      intensity,
      ...(enterPlan ? { enter_plan: true } : {}),
    }),
  );
}

/** 切换引擎；跑过首条提示的会话由 core 拒绝（`engine_locked`）。 */
export async function setSessionEngine(sessionId: string, engine: SessionEngine): Promise<void> {
  if (sessionId === "draft-session") {
    patchDraft({ engine }, { engine });
    return;
  }
  applyInfo(await rpc.call<SessionInfo>("session/set_engine", { session_id: sessionId, engine }));
}

/** 切换自主程度：随时可改、立即生效，只决定之后的确认由谁应答。 */
export async function setSessionAutonomy(
  sessionId: string,
  autonomy: SessionAutonomy,
): Promise<void> {
  if (sessionId === "draft-session") {
    patchDraft({ autonomy }, { autonomy });
    return;
  }
  applyInfo(
    await rpc.call<SessionInfo>("session/set_autonomy", { session_id: sessionId, autonomy }),
  );
}

export async function setSessionPermission(
  sessionId: string,
  permission: SessionPermission,
  clearGrants = false,
): Promise<void> {
  const draft = sessionId === "draft-session" ? useSessions.getState().draftSession : null;
  const options = await permissionOptions(sessionId, draft?.cwd);
  requireAvailable(options, permission);
  if (sessionId === "draft-session") {
    if (!draft || draft !== useSessions.getState().draftSession) throw new Error(t("perm.refresh"));
    patchDraft({ permission }, { permission });
    return;
  }
  const info = await rpc
    .call<SessionInfo>("session/set_permission", {
      session_id: sessionId,
      permission,
      clear_grants: clearGrants,
      policy_version: options.version,
    })
    .catch((error: unknown) => {
      invalidatePermissions();
      throw error;
    });
  if (info.permission !== permission) {
    invalidatePermissions();
    throw new Error(t("perm.refresh"));
  }
  applyInfo(info);
}

/** 切换模型（selector 可带 `:level`）；返回 core 的容量检查结果供调用方提示。 */
export async function setSessionModel(
  sessionId: string,
  selector: string,
): Promise<SessionSetModelResult | null> {
  if (sessionId === "draft-session") {
    const draft = useSessions.getState().draftSession;
    if (!draft) return null;
    const reply = await rpc.call<{ kind: "updated"; data: string }>("config/manage", {
      action: "select_model",
      cwd: draft.cwd,
      selector,
    });
    patchDraft({ model: reply.data }, { model: reply.data });
    await useConnection.getState().refreshConfig({ fresh: true });
    return null;
  }
  const result = await rpc.call<SessionSetModelResult>("session/set_model", {
    session_id: sessionId,
    selector,
  });
  applyInfo(result.session);
  await useConnection.getState().refreshConfig({ fresh: true });
  return result;
}

/** 开关 Fast Mode：会话级偏好，只在当前模型支持时影响请求。 */
export async function setSessionFastMode(sessionId: string, enabled: boolean): Promise<void> {
  if (sessionId === "draft-session") {
    patchDraft({ fast: enabled }, { fast_mode: enabled });
    return;
  }
  applyInfo(
    await rpc.call<SessionInfo>("session/set_fast_mode", { session_id: sessionId, enabled }),
  );
}

/** 手动压缩上下文；可选指定仅用于本次压缩的模型选择器，完成后刷新上下文占用。断线时不伪造失败。 */
export async function compactSession(sessionId: string, model?: string): Promise<CompactResult> {
  const trimmed = model?.trim();
  const selector = trimmed?.startsWith("model://")
    ? trimmed.slice("model://".length).trim()
    : trimmed;
  useUi.setState((state) => ({
    compactingSessions: { ...state.compactingSessions, [sessionId]: true },
  }));
  try {
    const result = await rpc.call<CompactResult>("session/compact", {
      session_id: sessionId,
      ...(selector ? { model: selector } : {}),
    });
    void refreshSideData(sessionId);
    return result;
  } finally {
    useUi.setState((state) => {
      const { [sessionId]: _, ...rest } = state.compactingSessions;
      return { compactingSessions: rest };
    });
  }
}

export async function shakeMedia(sessionId: string): Promise<void> {
  const result = await rpc.call<SessionShakeMediaResult>("session/shake_media", {
    session_id: sessionId,
  });
  if (result.removed === 0) {
    toast(t("slash.shake_empty"));
    return;
  }
  void refreshSideData(sessionId);
  toast.success(t("slash.shake_removed", { count: result.removed }));
}

/** 发起手动压缩并统一反馈结果（`/compact` 与上下文浮层共用）。 */
export async function triggerSessionCompact(sessionId: string, model?: string): Promise<void> {
  const view = useTranscript.getState().bySession[sessionId];
  if (useUi.getState().compactingSessions[sessionId] || isCompacting(view)) return;
  try {
    const result = await compactSession(sessionId, model);
    if (result.method === "noop") {
      toast(t("slash.compact_empty"));
      return;
    }
    toast.success(
      t("slash.compacted", {
        before: result.tokens_before.toLocaleString(),
        after: result.tokens_after.toLocaleString(),
      }),
    );
  } catch (error) {
    if (error instanceof RpcError && error.code === ErrorCode.ConnectionClosed) return;
    toast.error(
      t("slash.compact_failed", { error: error instanceof Error ? error.message : String(error) }),
    );
  }
}

function skillsCommandText(action: SkillsCompactAction): string {
  return action === "missing"
    ? "/compact-skills"
    : action === "clear"
      ? "/compact-skills cleanup all"
      : `/compact-skills ${action}`;
}

/** 用 Core 推送的 `SkillsCompactSnapshot` 统一驱动全局 `skillsWorking` 与便签卡片（支持刷新/跨端恢复）。 */
export function applySkillsSnapshot(snapshot: SkillsCompactSnapshot): void {
  const active =
    snapshot.phase === "preparing" ||
    snapshot.phase === "generating" ||
    snapshot.phase === "committing" ||
    snapshot.phase === "cleaning";
  const targetSession =
    snapshot.session_id ??
    skillsNoteByOp.get(snapshot.operation_id)?.sessionId ??
    pendingLocalSkillsNote?.sessionId ??
    useTabs.getState().active ??
    "draft-session";

  useUi.getState().set({ skillsWorking: active ? targetSession : null });

  let tracked = skillsNoteByOp.get(snapshot.operation_id);
  if (!tracked && pendingLocalSkillsNote) {
    tracked = pendingLocalSkillsNote;
    pendingLocalSkillsNote = null;
    skillsNoteByOp.set(snapshot.operation_id, tracked);
  }
  const noteSession = tracked?.sessionId ?? targetSession;
  const noteId = tracked?.noteId ?? `skills-${snapshot.operation_id}`;
  if (!tracked) {
    skillsNoteByOp.set(snapshot.operation_id, { sessionId: noteSession, noteId });
  }

  let text: string;
  let tone: "info" | "error" = "info";
  let loading = active;
  let data: SkillsCompactNoteData;

  switch (snapshot.phase) {
    case "preparing":
      text = t("skills.preparing");
      data = { action: snapshot.action, phase: "preparing" };
      break;
    case "cleaning":
      text = t("skills.cleaning");
      data = { action: snapshot.action, phase: "cleaning" };
      break;
    case "generating":
    case "committing": {
      const done = snapshot.completed ?? 0;
      const total = snapshot.total ?? 0;
      const skipped = snapshot.skipped ?? 0;
      const stage =
        snapshot.phase === "committing" ? t("skills.committing") : t("skills.compacting");
      text = t("skills.progress", {
        stage,
        done,
        total,
        skipped,
      });
      data = {
        action: snapshot.action,
        phase: snapshot.phase,
        progress: {
          completed: done,
          total,
          skipped,
        },
      };
      break;
    }
    case "done": {
      const result = snapshot.result ?? undefined;
      text = result ? [result.message, ...result.warnings].join("\n") : t("skills.compacting");
      data = { action: snapshot.action, phase: "done", result };
      loading = false;
      break;
    }
    case "cancelled": {
      const message = t("skills.failed", { error: t("finish.Cancelled") });
      text = message;
      tone = "error";
      data = { action: snapshot.action, phase: "error", error: message };
      loading = false;
      break;
    }
    case "failed": {
      const message = t("skills.failed", { error: snapshot.error ?? t("rpc.failed") });
      text = message;
      tone = "error";
      data = { action: snapshot.action, phase: "error", error: message };
      loading = false;
      break;
    }
  }

  const store = useTranscript.getState();
  if (store.bySession[noteSession]) {
    store.mutate(noteSession, (view) => {
      const block = findNote(view, noteId);
      if (block) {
        block.text = text;
        block.tone = tone;
        block.loading = loading;
        block.body = { kind: "skills-compact", data };
      } else {
        view.blocks.push({
          kind: "note",
          id: noteId,
          command: skillsCommandText(snapshot.action),
          tone,
          text,
          atMs: Date.now(),
          loading,
          body: { kind: "skills-compact", data },
        });
      }
    });
  }

  if (!active) {
    skillsNoteByOp.delete(snapshot.operation_id);
    if (snapshot.phase === "done" && noteSession !== "draft-session") {
      void refreshSideData(noteSession);
    }
  }
}

rpc.on("skills/progress", applySkillsSnapshot);

/** 独立前台操作；状态由 Core 全局投影与 `skills/progress` 驱动，断线时不伪造失败。 */
export async function compactSkills(sessionId: string, action: SkillsCompactAction): Promise<void> {
  if (
    useUi.getState().skillsWorking ||
    Object.values(useTranscript.getState().bySession).some((view) => view.running)
  ) {
    throw new Error(t("skills.busy"));
  }
  const draft = sessionId === "draft-session" ? useSessions.getState().draftSession : null;
  useUi.getState().set({ skillsWorking: sessionId });
  const noteId = `skills-${randomId()}`;
  const isClean = action === "cleanup" || action === "clear";
  const initialText = isClean ? t("skills.cleaning") : t("skills.preparing");
  pendingLocalSkillsNote = { sessionId, noteId };
  const store = useTranscript.getState();
  store.mutate(sessionId, (view) => {
    view.blocks.push({
      kind: "note",
      id: noteId,
      command: skillsCommandText(action),
      tone: "info",
      text: initialText,
      atMs: Date.now(),
      loading: true,
      body: {
        kind: "skills-compact",
        data: { action, phase: isClean ? "cleaning" : "preparing" },
      },
    });
  });
  const patchNote = (patch: {
    text: string;
    tone?: "info" | "error";
    loading?: boolean;
    data: SkillsCompactNoteData;
  }) => {
    store.mutate(sessionId, (view) => {
      const block = findNote(view, noteId);
      if (block) {
        block.text = patch.text;
        if (patch.tone) block.tone = patch.tone;
        if (patch.loading !== undefined) block.loading = patch.loading;
        block.body = { kind: "skills-compact", data: patch.data };
      }
    });
  };
  let disconnected = false;
  try {
    const result = await rpc.call<SkillsCompactResult>("skills/compact", {
      action,
      ...(sessionId === "draft-session"
        ? { cwd: draft?.cwd, model: draft?.model }
        : { session_id: sessionId }),
    });
    patchNote({
      text: [result.message, ...result.warnings].join("\n"),
      tone: "info",
      loading: false,
      data: { action, phase: "done", result },
    });
    if (sessionId !== "draft-session") void refreshSideData(sessionId);
  } catch (error) {
    // 断线不代表 Core 侧技能压缩失败：保留运行态与便签，等重连 attach 的 `skills_compact` 恢复。
    if (error instanceof RpcError && error.code === ErrorCode.ConnectionClosed) {
      disconnected = true;
      return;
    }
    const message = t("skills.failed", {
      error: error instanceof Error ? error.message : String(error),
    });
    patchNote({
      text: message,
      tone: "error",
      loading: false,
      data: { action, phase: "error", error: message },
    });
  } finally {
    if (pendingLocalSkillsNote?.noteId === noteId) pendingLocalSkillsNote = null;
    if (!disconnected) {
      useUi.getState().set({ skillsWorking: null });
    }
  }
}

/** 删除成功后的统一收尾：关标签页、清订阅、丢 transcript、从列表移除。 */
function finalizeDeleted(sessionIds: string[], refresh = true): void {
  for (const id of sessionIds) {
    clearSubagentFocus(id);
    cancelViewReads(id);
    dropSubscription(id);
    dropAuxiliarySessionStores(id);
    useTabs.getState().close(id);
    usePanel.getState().dropSession(id);
    useTranscript.getState().drop(id);
    const sessions = useSessions.getState();
    // 已收到服务端删除通知时保留删除版本，避免在途列表响应重新插入该会话。
    if (sessions.statuses[id]?.state !== "deleted") sessions.remove(id);
  }
  if (!refresh) return;
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
}

export async function deleteSession(
  sessionId: string,
  worktreeAction?: WorktreeDeleteAction,
): Promise<void> {
  await rpc.call("session/delete", {
    session_id: sessionId,
    ...(worktreeAction ? { worktree_action: worktreeAction } : {}),
  });
  finalizeDeleted([sessionId]);
}

/** 限制并发删除数，返回成功的 ID，保留未删除的会话。 */
export async function deleteSessions(
  sessionIds: string[],
  {
    worktreeAction,
    refresh = true,
  }: { worktreeAction?: WorktreeDeleteAction; refresh?: boolean } = {},
): Promise<string[]> {
  const removed: string[] = [];
  const concurrency = 6;
  for (let i = 0; i < sessionIds.length; i += concurrency) {
    const batch = sessionIds.slice(i, i + concurrency);
    const results = await Promise.allSettled(
      batch.map((id) =>
        rpc.call("session/delete", {
          session_id: id,
          ...(worktreeAction ? { worktree_action: worktreeAction } : {}),
        }),
      ),
    );
    removed.push(...batch.filter((_, index) => results[index].status === "fulfilled"));
  }
  if (removed.length > 0) finalizeDeleted(removed, refresh);
  return removed;
}

export async function renameSession(sessionId: string, title: string): Promise<void> {
  const trimmed = title.trim();
  if (!trimmed) return;
  const info = await rpc.call<SessionInfo>("session/rename", {
    session_id: sessionId,
    title: trimmed,
  });
  useSessions.getState().patch(info);
  useTranscript.getState().mutate(sessionId, (view) => {
    view.info = info;
  });
}

export async function regenerateSessionTitle(sessionId: string): Promise<void> {
  await rpc.call("session/regenerate_title", { session_id: sessionId });
}

/**
 * 分叉会话：整会话分叉（省略 `entryId`）或从指定历史消息处分叉。
 * 自动切入新分叉会话；若 `entryId` 指向普通用户消息，将后端重写上传路径后的该条消息回填到新会话输入框。
 */
export async function forkSession(
  sessionId: string,
  options?: { entryId?: string; title?: string },
): Promise<SessionInfo> {
  const result = await rpc.call<SessionForkResult>("session/fork", {
    session_id: sessionId,
    ...(options?.entryId ? { entry_id: options.entryId } : {}),
    ...(options?.title?.trim() ? { title: options.title.trim() } : {}),
  });
  const forkId = result.session.id;
  await openSession(forkId);
  if (result.restored_user) {
    const restored = entriesToBlocks([result.restored_user]).find(
      (block): block is Extract<ReturnType<typeof entriesToBlocks>[number], { kind: "user" }> =>
        block.kind === "user",
    );
    if (restored) {
      useComposer.getState().restore(forkId, {
        text: restored.text,
        images: restored.images.map((source, index) => ({
          id: `${restored.id}:image:${index}`,
          number: restored.imageNumbers?.[index],
          name: `Image ${restored.imageNumbers?.[index] ?? index + 1}`,
          source,
        })),
        files: (restored.attachments ?? []).flatMap((attachment, index) =>
          attachment.kind === "file" && attachment.ref
            ? [
                {
                  id: `${restored.id}:file:${index}`,
                  name: attachment.ref.slice(1),
                  path: attachment.path,
                  size: 0,
                },
              ]
            : [],
        ),
      });
    }
  }
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
  return result.session;
}

/**
 * 从某条消息回退：core 在当前会话内原地截断，截掉的尾部留在 core 内存里，可用 `redo` 接回。
 * 目标是用户消息时，原文回到输入框供修改后重发。返回可前滚到的最后一条条目 id。
 */
export async function rewind(
  sessionId: string,
  entryId: string,
  restoreText?: string,
): Promise<string | undefined> {
  const view = useTranscript.getState().bySession[sessionId];
  let original = view?.blocks.find((block) => block.kind === "user" && block.entryId === entryId);
  // 窗口内的消息不常驻实时转写，在执行回退之前保留原附件。
  if (restoreText !== undefined && !original && view?.historyWindow) {
    const payload = await readHistoryView(sessionId, { kind: "entry", id: entryId });
    if (payload.kind !== "entry") throw new Error(t("hist.type_changed"));
    original = entriesToBlocks([payload.entry])[0];
  }
  const full =
    restoreText !== undefined && original?.kind === "user" && original.history
      ? await readHistoryView(sessionId, { kind: "entry", id: original.history.id })
      : undefined;
  await rpc.call<SessionLoadResult>("session/rewind", {
    session_id: sessionId,
    entry_id: entryId,
    max_entries: 0,
    omit_auxiliary: true,
  });
  await reopenWith(sessionId);
  if (restoreText !== undefined) {
    const numbers =
      full?.kind === "entry"
        ? messageImageNumbers(full.entry.message)
        : original?.kind === "user"
          ? original.imageNumbers
          : undefined;
    useComposer.getState().restore(sessionId, {
      text: restoreText,
      images:
        original?.kind === "user"
          ? (full?.kind === "entry" ? messageImages(full.entry.message) : original.images).map(
              (source, index) => ({
                id: `${original.id}:image:${index}`,
                number: numbers?.[index],
                name: `Image ${numbers?.[index] ?? index + 1}`,
                source,
              }),
            )
          : [],
      files:
        original?.kind === "user"
          ? (original.attachments ?? []).flatMap((attachment, index) =>
              attachment.kind === "file" && attachment.ref
                ? [
                    {
                      id: `${original.id}:file:${index}`,
                      name: attachment.ref.slice(1),
                      path: attachment.path,
                      size: 0,
                    },
                  ]
                : [],
            )
          : [],
    });
  }
  // 回退结果不带可前滚的尾部，只有 load_page 返回；取一条就够拿到栈顶 id。
  const page = await loadHistoryPage(rpc, {
    session_id: sessionId,
    max_entries: 0,
    max_message_bytes: 1024,
    redo_page: { max_entries: 0 },
    plan_page: { max_entries: 0 },
  });
  return page.redo_tip_entry_id ?? undefined;
}

/** 前滚：把最近一次回退截掉的尾部接回到 `entryId`（含该条目）。 */
export async function redo(sessionId: string, entryId: string): Promise<void> {
  await rpc.call<SessionLoadResult>("session/redo", {
    session_id: sessionId,
    entry_id: entryId,
    max_entries: 0,
    omit_auxiliary: true,
  });
  await reopenWith(sessionId);
}

/** 原地截断类操作（rewind/reask/redo）共用：原地重同步转写视图并同步会话列表。 */
export async function reopenWith(sessionId: string): Promise<void> {
  if (!useTabs.getState().open.includes(sessionId)) return;
  await resyncSession(sessionId).catch(() => undefined);
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
}

useConnection.subscribe((state, previous) => {
  if (state.config === previous.config) return;
  const draft = useSessions.getState().draftSession;
  if (draft && draft.model === undefined) {
    useTranscript.getState().mutate("draft-session", (view) => {
      view.info.model = state.config?.default_model ?? "";
    });
  }
});

// 另一端卸载或删除会话时刷新列表。
subscribeSessionUpdate(({ update }) => {
  if (update.type !== "session_unloaded") return;
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
});

// 全局摘要与会话事件分开投递。给有序事件留出追平时间，只修复仍不一致的当前会话。
let checkOperation: ReturnType<typeof setTimeout> | undefined;
useSessions.subscribe(({ statuses }, previous) => {
  const id = useTabs.getState().active;
  if (!id || id === "draft-session" || statuses[id] === previous.statuses[id]) return;
  const status = statuses[id];
  clearTimeout(checkOperation);
  if (!status || status.state === "deleted") return;
  const operationId = status.active_operation_id ?? null;
  const outOfSync = () => {
    const view = useTranscript.getState().bySession[id];
    return view && (view.activeOperationId !== operationId || !getSubscription(id));
  };
  if (!outOfSync()) return;
  checkOperation = setTimeout(() => {
    if (useTabs.getState().active !== id || isSessionSyncing(id) || !outOfSync()) return;
    void resyncSession(id).catch(() => undefined);
  }, 750);
});

// ---------- 连接事件 ----------

clientListeners.status.add((status) => {
  // 离线仅标记订阅待同步，保留当前视图、流式片段与交互卡片，等待重连恢复。
  if (status === "offline") {
    clearTimeout(checkOperation);
    markAllDisconnected();
    advanceStatusEpoch();
  }
});

clientListeners.ready.add(() => {
  void (async () => {
    const bootstrap = Promise.all(
      [useSessions.getState().refresh(), useConnection.getState().refreshConfig()].map((task) =>
        task.catch(() => undefined),
      ),
    );
    useTabs.getState().finishRestore();
    const { active } = useTabs.getState();
    const toResync = new Set<string>();
    if (active && active !== "draft-session") {
      toResync.add(active);
    }
    // 恢复只读观察与需接收当轮回执的 Steer。
    for (const { sessionId, mode } of activeSubscriptions()) {
      if (sessionId === "draft-session" || !useTranscript.getState().bySession[sessionId]) continue;
      if (
        mode === "observe" ||
        useComposer.getState().pending[sessionId]?.some((item) => item.kind === "steer")
      ) {
        toResync.add(sessionId);
      }
    }
    for (const stack of Object.values(useUi.getState().focusedAgents)) {
      const top = stack.at(-1);
      if (top) toResync.add(top);
    }
    // 非活跃且不再需要保持订阅的视图直接清掉订阅，等切回时懒 attach。
    for (const id of Object.keys(useTranscript.getState().bySession)) {
      if (id !== "draft-session" && !toResync.has(id)) {
        dropSubscription(id);
      }
    }
    if (toResync.size > 0) {
      // 重连时优先同步当前会话，其余观察中会话限流并发，避免瞬时请求洪峰。
      const queue = [...toResync];
      const MAX_CONCURRENT_RESYNC = 4;
      let cursor = 0;
      const worker = async () => {
        while (cursor < queue.length) {
          const id = queue[cursor++];
          await resyncSession(id).catch(() => undefined);
        }
      };
      const workers = Array.from({ length: Math.min(MAX_CONCURRENT_RESYNC, queue.length) }, worker);
      await Promise.all([bootstrap, ...workers]);
      return;
    }
    await bootstrap;
    // 首屏草稿建于连上之前，那时没有会话列表与 config.cwd 可选默认目录；连上后按同一规则重建。
    if (
      useTabs.getState().active === "draft-session" &&
      !useSessions.getState().draftSession?.cwd
    ) {
      createQuickSession(undefined, "init");
    }
  })();
});
