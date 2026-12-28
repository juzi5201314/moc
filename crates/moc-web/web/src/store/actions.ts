// 跨组件共享的会话动作：发送提示、续跑（session/retry）、重答（session/reask）、手动 Bash、
// 计划审批，以及提示结束后的待发队列续发。
//
// Unattended 自动批准、`reask → retry`、`plan_approve → execute` 由 Core 原子交接；
// 断线导致 RPC 失败时保留当前运行态等待重连同步，待发队列仅在在线且同步完成后续发。

import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { leadSelector, parseSelector } from "@/lib/models";
import { invalidateActiveToolIndex } from "@/lib/transcript-model";
import { uploadSessionFile } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import { ErrorCode, RpcError } from "@/protocol/errors";
import type {
  BashResult,
  GrillIntensity,
  InputPart,
  PlanAction,
  PromptMode,
  PromptResult,
  SessionDismissDegradationResult,
  SessionEngine,
  SessionLoadResult,
  SessionPlanApproveResult,
} from "@/protocol/types";
import {
  type ComposerFile,
  type Draft,
  type PendingItem,
  retainDraftImages,
  splitDraftImages,
  takeSubmittedDraft,
  toInput,
  useComposer,
} from "./composer";
import { selectModels, useConnection } from "./connection";
import {
  newSession,
  openSession,
  setSessionAutonomy,
  setSessionPermission,
  syncEntryIds,
} from "./lifecycle";
import { usePanel } from "./panel";
import { useSessions } from "./sessions";
import { isSessionSyncing } from "./subscriptions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";
import { dispatchPaused, useUi } from "./ui";
import { useWorktrees } from "./worktrees";

export type SendOptions = {
  mode?: PromptMode;
  /** 原子切入 Plan 模式后再执行本条提示（`/plan <prompt>` 用）。 */
  enterPlan?: boolean;
  /** 原子创建并激活持久目标后再执行首轮提示（`/goal <objective>` 用）。 */
  enterGoal?: boolean;
  /** 原子设置 Grill 访谈强度后再执行本条提示（`/grill [level] <prompt>` 用）。 */
  grill?: GrillIntensity;
  swarm?: boolean;
  echo?: boolean;
  /** 计划执行等自动生成的提示不算用户手动发送的新消息。 */
  automatic?: boolean;
  /** 还没有服务端路径的文件（草稿会话里选的本地文件）：建出会话后先上传再发送；
   * 上传失败时把 `draft` 恢复进输入框。 */
  uploads?: { files: ComposerFile[]; draft: Draft };
};

function isPreStartRejectionError(error: unknown): boolean {
  if (!(error instanceof RpcError)) return false;
  if (
    typeof error.data === "object" &&
    error.data !== null &&
    "prompt_started" in error.data &&
    (error.data as { prompt_started?: unknown }).prompt_started === false
  ) {
    return true;
  }
  return (
    error.code === ErrorCode.InvalidParams ||
    error.code === ErrorCode.SessionBusy ||
    error.code === ErrorCode.SessionLocked
  );
}

function restoreDraftIfIdle(sessionId: string, draft: Draft): void {
  const composer = useComposer.getState();
  const current = composer.drafts[sessionId];
  const userTyped = Boolean(
    current &&
      (current.text.length > 0 || current.files.length > 0 || (current.pastes?.length ?? 0) > 0),
  );
  if (!userTyped) composer.restore(sessionId, draft);
}

function errorText(error: unknown): string {
  return error instanceof RpcError || error instanceof Error ? error.message : String(error);
}

function isTransportClosed(error: unknown): boolean {
  return error instanceof RpcError && error.code === ErrorCode.ConnectionClosed;
}

/** 本端发起、RPC 尚未返回的提示所在会话。 */
const ownPrompts = new Set<string>();
/** 本端已声明 `session/continuation_hold` 让位的会话。 */
const continuationHeld = new Set<string>();
/** 从待发队列弹出、尚在途中的提示所在会话（避免释放 RPC 与 `session/prompt` 竞态）。 */
const inflightQueued = new Set<string>();

function hasQueuedItem(pending: readonly PendingItem[] | undefined): boolean {
  return Boolean(pending?.some((item) => item.kind === "queue"));
}

/** 同步当前连接对该会话的 `session/continuation_hold` 状态；离线或草稿会话跳过。 */
export function syncContinuationHold(sessionId: string): void {
  if (sessionId === "draft-session") return;
  const conn = useConnection.getState();
  if (conn.status !== "online") {
    continuationHeld.delete(sessionId);
    return;
  }
  const shouldHold =
    hasQueuedItem(useComposer.getState().pending[sessionId]) || inflightQueued.has(sessionId);
  const currentlyHeld = continuationHeld.has(sessionId);
  if (shouldHold === currentlyHeld) return;
  if (shouldHold) continuationHeld.add(sessionId);
  else continuationHeld.delete(sessionId);
  void rpc
    .call("session/continuation_hold", { session_id: sessionId, held: shouldHold })
    .catch(() => {
      if (shouldHold) continuationHeld.delete(sessionId);
      else continuationHeld.add(sessionId);
    });
}

useComposer.subscribe((state, prev) => {
  if (state.pending === prev.pending) return;
  const ids = new Set([...Object.keys(state.pending), ...Object.keys(prev.pending)]);
  for (const sid of ids) {
    if (state.pending[sid] !== prev.pending[sid]) {
      syncContinuationHold(sid);
    }
  }
});

useConnection.subscribe((state, prev) => {
  if (state.status === prev.status) return;
  if (state.status !== "online") {
    continuationHeld.clear();
    return;
  }
  for (const sid of Object.keys(useComposer.getState().pending)) {
    syncContinuationHold(sid);
  }
});

/** 该会话是否有本端发起、尚未返回的提示。 */
export function hasOwnPrompt(sessionId: string): boolean {
  return ownPrompts.has(sessionId);
}

/** 发起本端提示；正常返回后补齐持久化 ID 并续发队列，断线时保留运行态等待重连同步。 */
async function ownPrompt(
  sessionId: string,
  call: (reportError: (text: string) => void) => Promise<void>,
): Promise<void> {
  const previousErrors = new Set(
    useTranscript
      .getState()
      .bySession[sessionId]?.blocks.filter(
        (block) => block.kind === "status" && block.tone === "error",
      )
      .map((block) => block.id),
  );
  ownPrompts.add(sessionId);
  let disconnected = false;
  try {
    await call((text) => {
      const transcript = useTranscript.getState();
      const reported = transcript.bySession[sessionId]?.blocks.some(
        (block) =>
          block.kind === "status" && block.tone === "error" && !previousErrors.has(block.id),
      );
      if (!reported) transcript.localStatus(sessionId, "error", text);
      transcript.failPrompt(sessionId);
    });
  } catch (error) {
    if (isTransportClosed(error)) {
      disconnected = true;
    } else {
      throw error;
    }
  } finally {
    ownPrompts.delete(sessionId);
    inflightQueued.delete(sessionId);
    if (!disconnected) {
      afterPrompt(sessionId);
      dispatchNext(sessionId);
      syncContinuationHold(sessionId);
    }
  }
}

/** 会话在线、同步完成、空闲、没有本端提示在跑且未暂停时，发出队首的队列项。 */
export function dispatchNext(sessionId: string): void {
  if (dispatchPaused(useUi.getState()) || ownPrompts.has(sessionId)) return;
  const conn = useConnection.getState();
  if ((conn.everOnline && conn.status !== "online") || isSessionSyncing(sessionId)) return;
  const view = useTranscript.getState().bySession[sessionId];
  if (!view || view.running || view.readOnly) return;
  const model = parseSelector(
    leadSelector(view.info.model),
    selectModels(useConnection.getState()),
  ).model;
  const acceptsImages = !model || Boolean(model.inputs?.includes("image"));
  for (const next of useComposer.getState().pending[sessionId] ?? []) {
    if (next.kind !== "queue") continue;
    const keepHold = continuationHeld.has(sessionId);
    if (keepHold) inflightQueued.add(sessionId);
    useComposer.getState().removePending(sessionId, next.key);
    const outgoing = splitDraftImages(next, acceptsImages);
    if (outgoing.keep.images.length > 0) {
      retainDraftImages(sessionId, outgoing.keep.images);
      toast.warning(t("cb.images_retained"));
    }
    const { text, images, files } = outgoing.send;
    const input = toInput(text, images, files);
    if (input.length === 0) {
      if (keepHold) {
        inflightQueued.delete(sessionId);
        syncContinuationHold(sessionId);
      }
      continue;
    }
    void sendPrompt(sessionId, input, { mode: next.mode });
    return;
  }
  syncContinuationHold(sessionId);
}

/** 草稿会话首次发送时向 core 创建真实会话并立即订阅，返回可用的会话 id。 */
async function materialize(sessionId: string): Promise<string> {
  if (sessionId !== "draft-session") return sessionId;
  const draft = useSessions.getState().draftSession;
  const localNotes =
    useTranscript
      .getState()
      .bySession[sessionId]?.blocks.filter((block) => block.kind === "note") ?? [];
  const worktreeSpec = draft?.worktree
    ? {
        base_branch: draft.worktree.baseBranch,
        remote: draft.worktree.remote,
        ...(draft.worktree.branch?.trim() ? { branch: draft.worktree.branch.trim() } : {}),
        carry_dirty: draft.worktree.carryDirty,
      }
    : undefined;
  if (worktreeSpec) useWorktrees.getState().setCreatingDraft(true);
  let info: Awaited<ReturnType<typeof newSession>>;
  try {
    info = await newSession({
      cwd: draft?.cwd,
      model: draft?.model,
      engine: draft?.engine,
      plan: draft?.plan,
      grill: draft?.grill,
      fast: draft?.fast,
      worktree: worktreeSpec,
    });
  } finally {
    if (worktreeSpec) useWorktrees.getState().setCreatingDraft(false);
  }
  // session/new 不带权限与自主程度参数：与核心返回值不同时在创建后补设。
  const tasks: Promise<void>[] = [];
  if (draft && draft.permission !== info.permission) {
    tasks.push(setSessionPermission(info.id, draft.permission));
  }
  if (draft && draft.autonomy !== info.autonomy) {
    tasks.push(setSessionAutonomy(info.id, draft.autonomy));
  }
  for (const result of await Promise.allSettled(tasks)) {
    if (result.status === "rejected") {
      useTranscript
        .getState()
        .localStatus(info.id, "warn", t("act.options_failed", { error: errorText(result.reason) }));
    }
  }
  // 草稿升格时只迁移本地显示块，不把命令结果加入发送给模型的 input。
  if (localNotes.length > 0) {
    useTranscript.getState().mutate(info.id, (view) => {
      view.blocks.unshift(...localNotes);
      invalidateActiveToolIndex(view);
    });
  }
  const composer = useComposer.getState();
  const remaining = composer.drafts[sessionId];
  if (remaining) {
    composer.restore(info.id, remaining);
    composer.deleteDrafts([sessionId]);
  }
  useSessions.getState().setDraftSession(null);
  useTabs.getState().replace("draft-session", info.id);
  usePanel.getState().migrateDraft(info.id);
  useTranscript.getState().drop("draft-session");
  return info.id;
}

function afterPrompt(sessionId: string): void {
  void syncEntryIds(sessionId).catch(() => undefined);
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
}

/** 确保发送消息的顶层会话立即进入侧栏并刷新时间（例如回退首条消息后重新发送）。 */
function ensureListed(sessionId: string): void {
  const info = useTranscript.getState().bySession[sessionId]?.info;
  if (!info || info.parent_session_id) return;
  const updatedAt = Math.max(info.updated_at_ms, Date.now());
  if (updatedAt !== info.updated_at_ms) {
    useTranscript.getState().mutate(sessionId, (view) => {
      view.info.updated_at_ms = updatedAt;
    });
  }
  useSessions.getState().upsert({ ...info, updated_at_ms: updatedAt });
}

/**
 * 发送一条提示。本地先插入用户块（`echo` 默认 true），流式内容走 session/update；
 * 若断线导致 RPC 失败，绝不生成本地假错误，等待重连 attach 恢复权威状态。
 */
export async function sendPrompt(
  sessionId: string,
  prompt: InputPart[],
  options: SendOptions = {},
): Promise<void> {
  if (useUi.getState().skillsWorking) {
    toast(t("act.skills_busy_send"));
    return;
  }
  if (isSessionSyncing(sessionId)) return;
  if (prompt.length === 0 && !options.uploads?.files.length) return;
  const submittedDraft = takeSubmittedDraft(sessionId) ?? options.uploads?.draft;
  let input = prompt;
  let target: string;
  try {
    target = await materialize(sessionId);
  } catch (error) {
    if (submittedDraft) restoreDraftIfIdle(sessionId, submittedDraft);
    if (!isTransportClosed(error)) {
      useTranscript
        .getState()
        .localStatus(sessionId, "error", t("act.create_failed", { error: errorText(error) }));
    }
    return;
  }
  // 工作树依赖复原或 setup 失败时，保留新建会话并恢复用户输入草稿，等待用户在横幅中选择忽略/重试/回滚。
  if (useTranscript.getState().bySession[target]?.info.worktree?.status === "prepare_failed") {
    const fallbackText = input
      .flatMap((part) => (part.type === "text" ? [part.text] : []))
      .join("\n");
    const draft =
      submittedDraft ?? (fallbackText ? { text: fallbackText, images: [], files: [] } : undefined);
    if (draft) restoreDraftIfIdle(target, draft);
    ensureListed(target);
    return;
  }

  if (options.uploads && options.uploads.files.length > 0) {
    try {
      const uploaded = await Promise.all(
        options.uploads.files.map(async (file) => ({
          type: "file" as const,
          path: (await uploadSessionFile(target, file.blob ?? new Blob())).path,
          name: file.name,
        })),
      );
      input = [...input, ...uploaded];
    } catch (error) {
      useComposer.getState().restore(target, options.uploads.draft);
      useTranscript
        .getState()
        .localStatus(target, "error", t("act.upload_failed", { error: errorText(error) }));
      return;
    }
  }

  let localUserId: string | null = null;
  if (options.echo ?? true) {
    const text = input.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n");
    const images = input.flatMap((part) => (part.type === "image" ? [part.source] : []));
    const attachments = input.flatMap((part) =>
      part.type === "file"
        ? [{ path: part.path, kind: "file" as const, ref: `#${part.name}` }]
        : [],
    );
    localUserId = useTranscript.getState().localUser(target, text, images, attachments);
  }
  ensureListed(target);
  if (!options.automatic) useSessions.getState().bumpSession(target);
  await ownPrompt(target, async (reportError) => {
    if (options.swarm) usePanel.getState().openTab(target, { kind: "swarm" }, { preview: false });
    try {
      await rpc.call<PromptResult>(options.swarm ? "swarm/start" : "session/prompt", {
        session_id: target,
        input,
        ...(!options.swarm && options.mode ? { mode: options.mode } : {}),
        ...(!options.swarm && options.enterPlan ? { enter_plan: true } : {}),
        ...(!options.swarm && options.enterGoal ? { enter_goal: true } : {}),
        ...(!options.swarm && options.grill ? { grill: options.grill } : {}),
      });
    } catch (error) {
      if (isTransportClosed(error)) throw error;
      const transcript = useTranscript.getState();
      const rejectedBeforeStart = Boolean(
        transcript.bySession[target]?.preStartRejected || isPreStartRejectionError(error),
      );
      if (localUserId && rejectedBeforeStart && transcript.rollbackLocalUser(target, localUserId)) {
        transcript.failPrompt(target);
        const fallbackText = input
          .flatMap((part) => (part.type === "text" ? [part.text] : []))
          .join("\n");
        const draft =
          submittedDraft ??
          (fallbackText ? { text: fallbackText, images: [], files: [] } : undefined);
        if (draft) restoreDraftIfIdle(target, draft);
        toast.error(t("act.send_failed", { error: errorText(error) }));
        return;
      }
      reportError(t("act.send_failed", { error: errorText(error) }));
    }
  });
}

/** 接着现有上下文继续跑：不追加用户消息，前一个回合未完成时 core 会先截断残余部分。 */
export async function retrySession(sessionId: string): Promise<void> {
  if (useUi.getState().skillsWorking) {
    toast(t("act.skills_busy_retry"));
    return;
  }
  const transcript = useTranscript.getState();
  const current = transcript.bySession[sessionId];
  if (isSessionSyncing(sessionId) || current?.readOnly || current?.running) return;
  transcript.mutate(sessionId, (view) => {
    // 先显示工作状态；真实提示 ID 和计时仍由 prompt_started 提供。
    view.running = true;
    view.recoverable = null;
  });
  await ownPrompt(sessionId, async (reportError) => {
    try {
      await rpc.call<PromptResult>("session/retry", { session_id: sessionId });
    } catch (error) {
      if (isTransportClosed(error)) throw error;
      const transcript = useTranscript.getState();
      const view = transcript.bySession[sessionId];
      // 服务端明确判定当前没有可重试内容（如最近一次已正常结束）：不往对话末尾追加红叉，避免死循环重试。
      if (error instanceof RpcError && error.code === ErrorCode.InvalidParams && !view?.live) {
        transcript.failPrompt(sessionId);
        toast.error(t("act.retry_failed", { error: errorText(error) }));
        return;
      }
      reportError(t("act.retry_failed", { error: errorText(error) }));
    }
  });
}

/**
 * 重新作答：core 截回未回答状态、弹出提问并在作答落库后原子接力 `retry`（`auto_retry: true`），
 * 前端不再单独补发 `session/retry`，避免发起端离线后无人续跑。
 */
export async function reanswerAsk(sessionId: string, toolCallId: string): Promise<void> {
  if (isSessionSyncing(sessionId)) return;
  await ownPrompt(sessionId, async (reportError) => {
    try {
      await rpc.call<SessionLoadResult>("session/reask", {
        session_id: sessionId,
        tool_call_id: toolCallId,
        max_entries: 0,
        omit_auxiliary: true,
        auto_retry: true,
      });
    } catch (error) {
      if (isTransportClosed(error)) throw error;
      reportError(t("act.reask_failed", { error: errorText(error) }));
    }
  });
}

/**
 * 手动执行 Bash：`!cmd` 写入 agent 上下文，`!!cmd` 只在界面显示。
 * 输出由 bash_started / tool_finished 事件落进转写；断线时不伪造本地失败。
 */
export async function runBash(
  sessionId: string,
  command: string,
  excludeFromContext: boolean,
): Promise<void> {
  if (isSessionSyncing(sessionId)) return;
  let target: string;
  try {
    target = await materialize(sessionId);
  } catch (error) {
    if (!isTransportClosed(error)) {
      useTranscript
        .getState()
        .localStatus(sessionId, "error", t("act.create_failed", { error: errorText(error) }));
    }
    return;
  }
  ensureListed(target);
  if (useTranscript.getState().bySession[target]?.info.worktree?.status === "prepare_failed") {
    return;
  }
  try {
    await rpc.call<BashResult>("session/bash", {
      session_id: target,
      command: { command, exclude_from_context: excludeFromContext },
    });
  } catch (error) {
    if (isTransportClosed(error)) return;
    useTranscript
      .getState()
      .localStatus(target, "error", t("act.bash_failed", { error: errorText(error) }));
  }
  void useSessions
    .getState()
    .refresh()
    .catch(() => undefined);
}

/**
 * 审批计划：`auto_execute: true` 让 Core 在压缩/新建会话后原子拉起后续执行操作，
 * 前端在 `execute_new_session` 时切到新会话并订阅，仅在 Core 未启动操作时兼容补发 `auto_prompt`。
 */
export async function approvePlan(
  sessionId: string,
  planId: string,
  action: PlanAction,
  executionEngine?: SessionEngine,
  executionModel?: string,
): Promise<void> {
  const result = await rpc.call<SessionPlanApproveResult>("session/plan_approve", {
    session_id: sessionId,
    plan_id: planId,
    action,
    ...(executionEngine ? { execution_engine: executionEngine } : {}),
    // 只有新会话执行才会带：原地/压缩执行始终用源会话当前模型。
    ...(executionModel ? { execution_model: executionModel } : {}),
    auto_execute: action !== "reject" && action !== "restore",
  });
  useTranscript.getState().mutate(sessionId, (view) => {
    const current = view.plans.find((item) => item.plan_id === planId);
    if (!current) return;
    if (action === "restore") current.status = "submitted";
    else if (action === "reject") current.status = "rejected";
    else current.status = "approved";
  });
  const view = useTranscript.getState().bySession[sessionId];
  if (view) {
    useSessions
      .getState()
      .patchPendingPlans(
        sessionId,
        view.plans.filter((plan) => plan.status === "submitted").length,
      );
  }
  if (action === "execute_new_session") await openSession(result.session_id);
  if (!result.started_operation_id && result.auto_prompt) {
    void sendPrompt(result.session_id, [{ type: "text", text: result.auto_prompt }], {
      automatic: true,
      echo: false,
    });
  }
}

/** 清除会话中全部待审计划，包括未打开或未分页加载的计划。 */
export async function dismissPendingPlans(sessionId: string): Promise<void> {
  const { plans } = await rpc.call<SessionLoadResult>("session/load", {
    session_id: sessionId,
    max_entries: 0,
    read_only: true,
  });
  for (const plan of plans ?? []) {
    if (plan.status === "submitted") await approvePlan(sessionId, plan.plan_id, "reject");
  }
}

/** 静音当前这一波疑似降智提醒并持久化；失败时回滚本地可见状态并提示错误。 */
export async function dismissDegradationNotice(sessionId: string, waveId: string): Promise<void> {
  let removed: { index: number; block: import("@/lib/transcript-model").Block } | undefined;
  useTranscript.getState().mutate(sessionId, (view) => {
    const index = view.blocks.findIndex(
      (block) => block.kind === "status" && block.degradation?.wave_id === waveId,
    );
    if (index >= 0) {
      removed = { index, block: structuredClone(view.blocks[index]) };
      view.blocks.splice(index, 1);
    }
  });
  try {
    await rpc.call<SessionDismissDegradationResult>("session/dismiss_degradation", {
      session_id: sessionId,
      wave_id: waveId,
    });
  } catch (error) {
    if (removed) {
      const restore = removed;
      useTranscript.getState().mutate(sessionId, (view) => {
        const exists = view.blocks.some(
          (block) => block.kind === "status" && block.degradation?.wave_id === waveId,
        );
        if (!exists) {
          view.blocks.splice(Math.min(restore.index, view.blocks.length), 0, restore.block);
        }
      });
    }
    toast.error(
      t("th.degradation_dismiss_failed", {
        error: error instanceof Error ? error.message : String(error),
      }),
    );
  }
}
