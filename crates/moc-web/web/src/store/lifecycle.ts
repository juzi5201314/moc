// 会话生命周期：打开（写租约 → 只读降级）、分页、关闭、新建、删除、重命名、回退、重连。
//
// 只有 `session/load` 会取跨进程写租约，所以打开时先 load（max_entries=0，省略辅助状态），
// 再通过可分块的历史读取取得展示转写、todo、目标与计划版本。

import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { routeOf } from "@/lib/route";
import {
  attachEntryIds,
  entriesToBlocks,
  historyDiffs,
  reconcileJobBlocks,
  type SkillsCompactNoteData,
} from "@/lib/transcript-model";
import { clientListeners, rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import { type HistoryPageParams, loadHistoryPage } from "@/protocol/history";
import type {
  CompactResult,
  ContextUsageResult,
  PluginListResult,
  SessionAutonomy,
  SessionEngine,
  SessionInfo,
  SessionLoadResult,
  SessionPermission,
  SessionSetModelResult,
  SkillsCompactAction,
  SkillsCompactResult,
} from "@/protocol/types";
import { useComposer } from "./composer";
import { useConnection } from "./connection";
import { useMcp } from "./mcp";
import { usePanel } from "./panel";
import { usePrefs } from "./prefs";
import { useSessionMeta } from "./session-meta";
import { type DraftSession, useSessions } from "./sessions";
import { useTabs } from "./tabs";
import { refreshAgents, refreshJobs, setReadOnlyReloader, useTranscript } from "./transcript";
import { clearSubagentFocus, requestComposerFocus, useUi } from "./ui";
import { cancelViewReads, startViewReads, viewReadSignal } from "./view-reads";

const PAGE_SIZE = 80;
const MAX_MESSAGE_BYTES = 65536;
const CLOSE_WAIT_MS = 5000;

/** 已在加载中的会话：防止重复点击并发两次 load。 */
const opening = new Map<string, { signal: AbortSignal; task: Promise<void> }>();
const closing = new Map<string, Promise<void>>();

/** `readOnly`：强制只读打开（子代理会话不抢父进程的写租约）；`notify`：失败时弹错误提示（默认开启）。 */
export type OpenOptions = { activate?: boolean; readOnly?: boolean; notify?: boolean };

/** 打开会话：加入标签并加载；已加载的只切换。若此前有未提交的空白新会话，自动丢弃。 */
export function openSession(sessionId: string, options: OpenOptions = {}): Promise<void> {
  if (sessionId !== "draft-session") {
    useSessions.getState().setDraftSession(null);
    useTranscript.getState().drop("draft-session");
    useTabs.getState().close("draft-session");
  }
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
  const pendingClose = closing.get(sessionId);
  if (pendingClose) {
    return pendingClose.then(() => {
      if (useTabs.getState().open.includes(sessionId)) return openSession(sessionId, options);
    });
  }
  if (useTranscript.getState().bySession[sessionId]) return Promise.resolve();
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
  ).finally(() => opening.delete(sessionId));
  opening.set(sessionId, { signal, task });
  return task;
}

/** 仅按只读加载会话转写到 transcript（不切换主舞台标签，供侧栏子代理标签使用）。 */
export function loadReadOnlySession(sessionId: string): Promise<void> {
  if (useTranscript.getState().bySession[sessionId]) return Promise.resolve();
  const existing = opening.get(sessionId);
  if (existing && !existing.signal.aborted) return existing.task;
  const signal = startViewReads(sessionId);
  const task = loadSession(sessionId, true, false, signal).finally(() => opening.delete(sessionId));
  opening.set(sessionId, { signal, task });
  return task;
}

async function loadSession(
  sessionId: string,
  requestedReadOnly: boolean,
  notify: boolean,
  signal: AbortSignal,
): Promise<void> {
  let leased = false;
  let committed = false;
  try {
    signal.throwIfAborted();
    const known = useSessions.getState().list.find((item) => item.id === sessionId);
    // 子代理会话只读查看，不抢父进程的写租约。
    const forceReadOnly = requestedReadOnly || Boolean(known?.parent_session_id);
    let loaded: SessionLoadResult;
    let readOnly = forceReadOnly;
    try {
      loaded = await rpc.call<SessionLoadResult>("session/load", {
        session_id: sessionId,
        max_entries: 0,
        omit_auxiliary: true,
        read_only: forceReadOnly,
      });
    } catch (error) {
      signal.throwIfAborted();
      if (!(error instanceof RpcError) || error.code !== ErrorCode.SessionLocked) throw error;
      readOnly = true;
      loaded = await rpc.call<SessionLoadResult>("session/load", {
        session_id: sessionId,
        max_entries: 0,
        omit_auxiliary: true,
        read_only: true,
      });
    }

    leased = !readOnly;
    signal.throwIfAborted();
    const page = await loadHistoryPage(
      rpc,
      {
        session_id: sessionId,
        max_entries: PAGE_SIZE,
        max_message_bytes: MAX_MESSAGE_BYTES,
        full_messages: true,
        redo_page: { max_entries: 0 },
        plan_page: { max_entries: 32 },
      },
      signal,
    );
    const planPages = [page.plans ?? []];
    let plansBefore = page.plans_before;
    while (plansBefore != null) {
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
      planPages.push(older.plans ?? []);
      plansBefore = older.plans_before;
    }

    signal.throwIfAborted();
    const store = useTranscript.getState();
    store.ensureView(page.session);
    store.mutate(sessionId, (view) => {
      view.info = page.session;
      view.readOnly = readOnly;
      view.holder = readOnly ? (loaded.session.lock ?? null) : null;
      view.blocks = entriesToBlocks(page.entries, page.child_calls ?? [], "p0-");
      view.diffs = historyDiffs(view.blocks);
      view.hasMore = page.has_more;
      view.beforeEntryId = page.entries[0]?.id;
      view.todos = page.todos ?? [];
      view.plans = planPages.reverse().flat();
      view.goal = page.goal ?? null;
    });
    if (!page.session.parent_session_id) {
      if (page.entries.length > 0 || page.has_more) {
        useSessions.getState().upsert(page.session);
      } else {
        // 无消息的空会话（如回退掉首条消息或刷新停留在空会话）不留在侧栏，与 session/list 口径一致。
        useSessions.getState().remove(sessionId);
      }
    }
    committed = true;
    void refreshJobs(sessionId).catch(() => undefined);
    if (!page.session.parent_session_id) void refreshAgents(sessionId).catch(() => undefined);
    void refreshSideData(sessionId);
  } catch (error) {
    if (signal.aborted) return;
    // 连接中断/尚未初始化属于瞬时状态，重连后会自动重开当前标签，不撤掉用户的持久化标签。
    const transient =
      error instanceof RpcError &&
      (error.code === ErrorCode.ConnectionClosed || error.code === ErrorCode.ServerNotInitialized);
    if (!transient) {
      // 打不开就撤掉标签并说明原因：否则主舞台停在加载占位，刷新后还会从持久化的标签重来一遍。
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
      if (leased)
        await rpc.call("session/unload", { session_id: sessionId }).catch(() => undefined);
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

/** 转写滚到顶时往前翻一页。 */
export async function loadOlder(sessionId: string): Promise<void> {
  const { hasMore, loadingOlder, beforeEntryId } =
    useTranscript.getState().bySession[sessionId] ?? {};
  const signal = viewReadSignal(sessionId);
  if (!signal || !hasMore || loadingOlder || !beforeEntryId) return;
  const mutate = useTranscript.getState().mutate;
  mutate(sessionId, (draft) => {
    draft.loadingOlder = true;
  });
  try {
    const result = await readViewPage({
      session_id: sessionId,
      before_entry_id: beforeEntryId,
      max_entries: PAGE_SIZE,
      max_message_bytes: MAX_MESSAGE_BYTES,
      full_messages: true,
      redo_page: { max_entries: 0 },
      plan_page: { max_entries: 0 },
    });
    if (!result || signal.aborted) return;
    const { page } = result;
    mutate(sessionId, (draft) => {
      const prefix = `p${page.entries[0]?.id ?? draft.seq}-`;
      const older = entriesToBlocks(page.entries, page.child_calls ?? [], prefix);
      draft.blocks = reconcileJobBlocks([...older, ...draft.blocks], Object.values(draft.jobs));
      draft.diffs = [...historyDiffs(older), ...draft.diffs];
      draft.hasMore = page.has_more;
      draft.beforeEntryId = page.entries[0]?.id;
    });
  } finally {
    if (!signal.aborted)
      mutate(sessionId, (draft) => {
        draft.loadingOlder = false;
      });
  }
}

/** 提示结束后补齐尚未拿到 entry id 的直播用户块与 `@` 附件（回退与附件预览依赖它）。 */
export async function syncEntryIds(sessionId: string): Promise<void> {
  const MAX_SYNC_PAGES = 8;
  let beforeEntryId: string | undefined;
  for (let pageIndex = 0; pageIndex < MAX_SYNC_PAGES; pageIndex++) {
    const result = await readViewPage({
      session_id: sessionId,
      ...(beforeEntryId ? { before_entry_id: beforeEntryId } : {}),
      max_entries: 128,
      max_message_bytes: 1024,
      redo_page: { max_entries: 0 },
      plan_page: { max_entries: 0 },
    });
    if (!result || result.signal.aborted) return;
    const { entries, has_more: hasMore } = result.page;
    if (entries.length === 0) return;
    let missingUserId = false;
    useTranscript.getState().mutate(sessionId, (view) => {
      attachEntryIds(view.blocks, entries);
      missingUserId = view.blocks.some((block) => block.kind === "user" && !block.entryId);
    });
    if (!missingUserId || !hasMore) return;
    const oldest = entries[0]?.id;
    if (!oldest || oldest === beforeEntryId) return;
    beforeEntryId = oldest;
  }
}

/** 子代理会话：状态变化时重拉最新一页（只读）。 */
export async function reloadReadOnly(sessionId: string): Promise<void> {
  const result = await readViewPage({
    session_id: sessionId,
    max_entries: PAGE_SIZE,
    max_message_bytes: MAX_MESSAGE_BYTES,
    full_messages: true,
    redo_page: { max_entries: 0 },
    plan_page: { max_entries: 0 },
  });
  if (!result || result.signal.aborted) return;
  const { page } = result;
  useTranscript.getState().mutate(sessionId, (view) => {
    view.info = page.session;
    view.blocks = entriesToBlocks(page.entries, page.child_calls ?? [], "p0-");
    view.diffs = historyDiffs(view.blocks);
    view.hasMore = page.has_more;
    view.beforeEntryId = page.entries[0]?.id;
  });
}

setReadOnlyReloader(reloadReadOnly);

/** 只读横幅「重新获取写权限」：丢掉视图后按写模式重开（调用方自行弹出获取失败提示）。 */
export async function reacquire(sessionId: string): Promise<void> {
  useTranscript.getState().drop(sessionId);
  await openSession(sessionId, { notify: false });
}

function waitForIdle(sessionId: string): Promise<void> {
  if (!useTranscript.getState().bySession[sessionId]?.running) return Promise.resolve();
  const { promise, resolve } = Promise.withResolvers<void>();
  const timer = window.setTimeout(done, CLOSE_WAIT_MS);
  const unsubscribe = useTranscript.subscribe((state) => {
    if (!state.bySession[sessionId]?.running) done();
  });
  function done() {
    window.clearTimeout(timer);
    unsubscribe();
    resolve();
  }
  return promise;
}

/**
 * 关闭标签。如果是空白临时新会话，直接丢弃且不触发后端 RPC。
 * 运行中的会话由调用方先确认；这里负责 cancel → 等收尾 → unload。
 * 只读会话不持有租约，直接移除。
 */
export function closeSession(sessionId: string): Promise<void> {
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
    useSessions.getState().setDraftSession(null);
    useTranscript.getState().drop(sessionId);
    return;
  }
  const { readOnly, running } = useTranscript.getState().bySession[sessionId] ?? {};
  if (readOnly === false) {
    if (running) {
      await rpc.call("session/cancel", { session_id: sessionId }).catch(() => undefined);
      await waitForIdle(sessionId);
    }
    await rpc.call("session/unload", { session_id: sessionId }).catch(() => undefined);
  }
  useTranscript.getState().drop(sessionId);
}

/** 释放写租约但保留标签（只读重开）。 */
export async function releaseSession(sessionId: string): Promise<void> {
  await rpc.call("session/unload", { session_id: sessionId });
  useTranscript.getState().mutate(sessionId, (view) => {
    view.readOnly = true;
    view.holder = null;
  });
}

export type NewSessionOptions = {
  cwd?: string;
  model?: string;
  engine?: SessionEngine;
  plan?: boolean;
  fast?: boolean;
};

export async function newSession(options: NewSessionOptions = {}): Promise<SessionInfo> {
  const info = await rpc.call<SessionInfo>("session/new", {
    cwd: options.cwd,
    model: options.model,
    engine: options.engine ?? "standard",
    plan_active: options.plan ?? false,
    fast_mode: options.fast ?? false,
  });
  // session/new 已取写租约；第一条消息落盘前 session/list 看不到它。
  useSessions.getState().upsert(info);
  const store = useTranscript.getState();
  store.ensureView(info);
  useTabs.getState().add(info.id);
  void refreshSideData(info.id);
  return info;
}

/**
 * 新建会话：先建本地空白草稿（draft），首条提示发出时才向 core 创建真实会话；
 * 草稿离开即丢弃，不在会话列表里留下空会话。
 */
export function createQuickSession(targetCwd?: string): SessionInfo {
  const activeId = useTabs.getState().active;
  const activeInfo =
    activeId && activeId !== "draft-session"
      ? useTranscript.getState().bySession[activeId]?.info
      : undefined;
  const { list } = useSessions.getState();
  const { workspaces, permission } = usePrefs.getState();
  const config = useConnection.getState().config;
  const cwd = targetCwd ?? activeInfo?.cwd ?? workspaces[0] ?? list[0]?.cwd ?? config?.cwd ?? "";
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
    fast_mode: fast,
    engine_locked: false,
    permission,
    created_at_ms: now,
    updated_at_ms: now,
  };

  useSessions.getState().setDraftSession({
    cwd,
    engine: "standard",
    autonomy: "default",
    plan: false,
    fast,
    permission,
  });
  useTranscript.getState().drop(draftInfo.id);
  useTranscript.getState().ensureView(draftInfo);
  useTabs.getState().add(draftInfo.id);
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

/** 欢迎页切换工作目录：只改草稿的 cwd，保留已选的模型、权限与输入，并预热新目录的 MCP 状态。 */
export function setDraftCwd(cwd: string): void {
  patchDraft({ cwd }, { cwd });
  if (cwd) {
    void useMcp
      .getState()
      .refresh({ cwd })
      .catch(() => undefined);
  }
}

/** 切换 plan 叠加态：草稿会话只改本地标记，真实会话走 `session/plan_mode`。 */
export async function togglePlanMode(sessionId: string, active: boolean): Promise<void> {
  if (sessionId === "draft-session") {
    patchDraft({ plan: active }, { plan_active: active });
    return;
  }
  applyInfo(await rpc.call<SessionInfo>("session/plan_mode", { session_id: sessionId, active }));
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
  if (sessionId === "draft-session") {
    patchDraft({ permission, permissionTouched: true }, { permission });
    if (usePrefs.getState().permission !== permission) {
      usePrefs.getState().set({ permission });
    }
    return;
  }
  const info = await rpc.call<SessionInfo>("session/set_permission", {
    session_id: sessionId,
    permission,
    clear_grants: clearGrants,
  });
  applyInfo(info);
  if (!clearGrants && usePrefs.getState().permission !== info.permission) {
    usePrefs.getState().set({ permission: info.permission });
  }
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
    await useConnection.getState().refreshConfig();
    return null;
  }
  const result = await rpc.call<SessionSetModelResult>("session/set_model", {
    session_id: sessionId,
    selector,
  });
  applyInfo(result.session);
  await useConnection.getState().refreshConfig();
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

/** 手动压缩上下文；完成后刷新上下文占用。 */
export async function compactSession(
  sessionId: string,
  instructions?: string,
): Promise<CompactResult> {
  const focus = instructions?.trim();
  useUi.setState((state) => ({
    compactingSessions: { ...state.compactingSessions, [sessionId]: true },
  }));
  try {
    const result = await rpc.call<CompactResult>("session/compact", {
      session_id: sessionId,
      ...(focus ? { instructions: focus } : {}),
    });
    void refreshSideData(sessionId);
    return result;
  } finally {
    useUi.setState((state) => {
      if (!state.compactingSessions[sessionId]) return state;
      const { [sessionId]: _, ...rest } = state.compactingSessions;
      return { compactingSessions: rest };
    });
  }
}

/** 发起手动压缩并统一反馈结果（`/compact` 与上下文浮层共用）。 */
export async function triggerSessionCompact(
  sessionId: string,
  instructions?: string,
): Promise<void> {
  if (useUi.getState().compactingSessions[sessionId]) return;
  try {
    const result = await compactSession(sessionId, instructions);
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
    toast.error(
      t("slash.compact_failed", { error: error instanceof Error ? error.message : String(error) }),
    );
  }
}

/** 独立前台操作；状态仅存本地滚动视图，不 materialize 草稿或写入 core。 */
export async function compactSkills(sessionId: string, action: SkillsCompactAction): Promise<void> {
  if (
    useUi.getState().skillsWorking ||
    Object.values(useTranscript.getState().bySession).some((view) => view.running)
  ) {
    throw new Error(t("skills.busy"));
  }
  const draft = sessionId === "draft-session" ? useSessions.getState().draftSession : null;
  useUi.getState().set({ skillsWorking: sessionId });
  const noteId = `skills-${crypto.randomUUID()}`;
  const isClean = action === "cleanup" || action === "clear";
  const command =
    action === "missing"
      ? "/compact-skills"
      : action === "clear"
        ? "/compact-skills cleanup all"
        : `/compact-skills ${action}`;
  const initialText = isClean ? t("skills.cleaning") : t("skills.preparing");
  const store = useTranscript.getState();
  store.mutate(sessionId, (view) => {
    view.blocks.push({
      kind: "note",
      id: noteId,
      command,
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
      const block = view.blocks.find((item) => item.id === noteId);
      if (block?.kind === "note") {
        block.text = patch.text;
        if (patch.tone) block.tone = patch.tone;
        if (patch.loading !== undefined) block.loading = patch.loading;
        block.body = { kind: "skills-compact", data: patch.data };
      }
    });
  };
  const unsubscribe = rpc.on("skills/progress", (progress) => {
    const phase = progress.phase === "committing" ? "committing" : "generating";
    const stage = phase === "committing" ? t("skills.committing") : t("skills.compacting");
    patchNote({
      text: t("skills.progress", {
        stage,
        done: progress.completed,
        total: progress.total,
        skipped: progress.skipped,
      }),
      data: {
        action,
        phase,
        progress: {
          completed: progress.completed,
          total: progress.total,
          skipped: progress.skipped,
        },
      },
    });
  });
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
    unsubscribe();
    useUi.getState().set({ skillsWorking: null });
  }
}

/** 删除成功后的统一收尾：关标签页、丢 transcript、从列表移除并重列。 */
function finalizeDeleted(sessionIds: string[]): void {
  for (const id of sessionIds) {
    clearSubagentFocus(id);
    useTabs.getState().close(id);
    usePanel.getState().dropSession(id);
    useTranscript.getState().drop(id);
    useSessions.getState().remove(id);
  }
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
}

export async function deleteSession(sessionId: string): Promise<void> {
  await rpc.call("session/delete", { session_id: sessionId });
  finalizeDeleted([sessionId]);
}

/**
 * 批量删除工作区下的会话。被锁（运行中 / 其他前端持有）的会话会失败，
 * 返回失败数量；成功的已从本地移除。
 */
export async function deleteSessions(sessionIds: string[]): Promise<number> {
  const results = await Promise.allSettled(
    sessionIds.map((id) => rpc.call("session/delete", { session_id: id })),
  );
  const removed = sessionIds.filter((_, index) => results[index].status === "fulfilled");
  if (removed.length > 0) finalizeDeleted(removed);
  return results.length - removed.length;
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

/**
 * 从某条消息回退：core 在当前会话内原地截断，截掉的尾部留在 core 内存里，可用 `redo` 接回。
 * 目标是用户消息时，原文回到输入框供修改后重发。返回可前滚到的最后一条条目 id。
 */
export async function rewind(
  sessionId: string,
  entryId: string,
  restoreText?: string,
): Promise<string | undefined> {
  const original = useTranscript
    .getState()
    .bySession[sessionId]?.blocks.find(
      (block) => block.kind === "user" && block.entryId === entryId,
    );
  await rpc.call<SessionLoadResult>("session/rewind", {
    session_id: sessionId,
    entry_id: entryId,
    max_entries: 0,
    omit_auxiliary: true,
  });
  await reopenWith(sessionId);
  if (restoreText !== undefined) {
    useComposer.getState().restore(sessionId, {
      text: restoreText,
      images:
        original?.kind === "user"
          ? original.images.map((source, index) => ({
              id: `${original.id}:image:${index}`,
              name: `Image ${index + 1}`,
              source,
            }))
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

/** 原地截断类操作（rewind/reask/redo）共用：重开转写视图并同步会话列表。 */
export async function reopenWith(sessionId: string): Promise<void> {
  if (!useTabs.getState().open.includes(sessionId)) return;
  useTranscript.getState().drop(sessionId);
  await openSession(sessionId);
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

usePrefs.subscribe((state, previous) => {
  if (state.permission === previous.permission) return;
  const draft = useSessions.getState().draftSession;
  if (draft && !draft.permissionTouched) {
    patchDraft({ permission: state.permission }, { permission: state.permission });
  }
});

// ---------- 连接事件 ----------

clientListeners.status.add((status) => {
  if (status === "offline") useTranscript.getState().interruptAll();
});

clientListeners.ready.add(() => {
  void (async () => {
    await Promise.all(
      [useSessions.getState().refresh(), useConnection.getState().refreshConfig()].map((task) =>
        task.catch(() => undefined),
      ),
    );
    // 重连后视图已失效：全部丢掉，只重开当前标签；其余开着的标签切到时再走
    // openSession 的懒加载，避免断线恢复瞬间对每个标签串行 load+分页的 RPC 风暴，
    // 也让写租约按需重取而不是在抢占窗口期集中争抢。
    // 草稿只存在于前端，core 里没有可重开的会话：保留视图，否则 session/load 必然 SESSION_NOT_FOUND。
    for (const id of Object.keys(useTranscript.getState().bySession)) {
      if (id !== "draft-session") useTranscript.getState().drop(id);
    }
    const { active } = useTabs.getState();
    if (active !== "draft-session") {
      if (active) await openSession(active).catch(() => undefined);
      return;
    }
    // 首屏草稿建于连上之前，那时没有会话列表与 config.cwd 可选默认目录；连上后按同一规则重建。
    if (!useSessions.getState().draftSession?.cwd) createQuickSession();
  })();
});
