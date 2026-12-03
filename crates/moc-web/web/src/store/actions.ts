// 跨组件共享的会话动作：发送提示、续跑（session/retry）、手动 Bash、计划审批，以及提示结束后的续发。
//
// core 在 session/prompt 的 RPC 返回前才释放提示锁，prompt_finished 推送时锁可能还没放；
// 所以本端发起的提示一律等 RPC 返回再续发队列或自动批准计划，否则会撞上 SESSION_BUSY。

import { toast } from "sonner";
import { t } from "@/lib/i18n";
import { leadSelector, parseSelector } from "@/lib/models";
import { uploadSessionFile } from "@/lib/web-api";
import { rpc } from "@/protocol/client";
import { RpcError } from "@/protocol/errors";
import type {
  BashResult,
  InputPart,
  PlanAction,
  PromptMode,
  PromptResult,
  SessionEngine,
  SessionLoadResult,
  SessionPlanApproveResult,
} from "@/protocol/types";
import {
  type ComposerFile,
  type Draft,
  retainDraftImages,
  splitDraftImages,
  toInput,
  useComposer,
} from "./composer";
import { selectModels, useConnection } from "./connection";
import {
  newSession,
  openSession,
  reopenWith,
  setSessionAutonomy,
  setSessionPermission,
  syncEntryIds,
} from "./lifecycle";
import { usePanel } from "./panel";
import { useSessionMeta } from "./session-meta";
import { useSessions } from "./sessions";
import { useTabs } from "./tabs";
import { useTranscript } from "./transcript";
import { dispatchPaused, useUi } from "./ui";

export type SendOptions = {
  mode?: PromptMode;
  echo?: boolean;
  /** 还没有服务端路径的文件（草稿会话里选的本地文件）：建出会话后先上传再发送；
   * 上传失败时把 `draft` 恢复进输入框。 */
  uploads?: { files: ComposerFile[]; draft: Draft };
};

function errorText(error: unknown): string {
  return error instanceof RpcError || error instanceof Error ? error.message : String(error);
}

/** 本端发起、RPC 尚未返回的提示所在会话。 */
const ownPrompts = new Set<string>();
/** unattended 下本端提示期间提交的计划：会话 → plan_id，等提示 RPC 返回后自动批准。 */
const autoApprovals = new Map<string, string>();

/** 该会话是否有本端发起、尚未返回的提示。 */
export function hasOwnPrompt(sessionId: string): boolean {
  return ownPrompts.has(sessionId);
}

/** 记下本端提示期间提交的计划，提示结束后按 unattended 自动批准「压缩并执行」。 */
export function deferAutoApproval(sessionId: string, planId: string): void {
  autoApprovals.set(sessionId, planId);
}

/** 发起本端提示；RPC 返回（锁已释放）后先处理待自动批准的计划，否则续发队列。 */
async function ownPrompt(
  sessionId: string,
  call: (reportError: (text: string) => void) => Promise<unknown>,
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
  } finally {
    // 请求失败时用户消息仍可能已经落库，回退入口也必须补齐持久化 ID。
    afterPrompt(sessionId);
    ownPrompts.delete(sessionId);
    const planId = autoApprovals.get(sessionId);
    autoApprovals.delete(sessionId);
    if (planId) void autoApprove(sessionId, planId);
    else dispatchNext(sessionId);
  }
}

/** 与 TUI 的临时提示对应：成功只弹 toast，失败才写进转写，用户需要手动审阅。 */
async function autoApprove(sessionId: string, planId: string): Promise<void> {
  try {
    await approvePlan(sessionId, planId, "execute_compacted");
    toast(t("act.auto_approved"), { description: t("act.auto_approved_desc") });
  } catch (error) {
    useTranscript
      .getState()
      .localStatus(sessionId, "error", t("act.auto_approve_failed", { error: errorText(error) }));
    dispatchNext(sessionId);
  }
}

/** 会话空闲、没有本端提示在跑且未暂停时，发出队首的队列项。 */
export function dispatchNext(sessionId: string): void {
  if (dispatchPaused(useUi.getState()) || ownPrompts.has(sessionId)) return;
  const view = useTranscript.getState().bySession[sessionId];
  if (!view || view.running || view.readOnly) return;
  const model = parseSelector(
    leadSelector(view.info.model),
    selectModels(useConnection.getState()),
  ).model;
  const acceptsImages = !model || Boolean(model.inputs?.includes("image"));
  for (const next of useComposer.getState().pending[sessionId] ?? []) {
    if (next.kind !== "queue") continue;
    useComposer.getState().removePending(sessionId, next.key);
    const outgoing = splitDraftImages(next, acceptsImages);
    if (outgoing.keep.images.length > 0) {
      retainDraftImages(sessionId, outgoing.keep.images);
      toast.warning(t("cb.images_retained"));
    }
    const { text, images, files } = outgoing.send;
    const input = toInput(text, images, files);
    if (input.length === 0) continue;
    void sendPrompt(sessionId, input, { mode: next.mode });
    return;
  }
}

/** 草稿会话首次发送时向 core 创建真实会话，返回可用的会话 id。 */
async function materialize(sessionId: string): Promise<string> {
  if (sessionId !== "draft-session") return sessionId;
  const draft = useSessions.getState().draftSession;
  const localNotes =
    useTranscript
      .getState()
      .bySession[sessionId]?.blocks.filter((block) => block.kind === "note") ?? [];
  const info = await newSession({
    cwd: draft?.cwd,
    model: draft?.model,
    engine: draft?.engine,
    plan: draft?.plan,
    fast: draft?.fast,
  });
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
 * 返回时提示已结束，再补 entry id 并刷新侧栏。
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
  if (prompt.length === 0 && !options.uploads?.files.length) return;
  let input = prompt;
  let target: string;
  try {
    target = await materialize(sessionId);
  } catch (error) {
    useTranscript
      .getState()
      .localStatus(sessionId, "error", t("act.create_failed", { error: errorText(error) }));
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

  if (options.echo ?? true) {
    const text = input.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n");
    const images = input.flatMap((part) => (part.type === "image" ? [part.source] : []));
    const attachments = input.flatMap((part) =>
      part.type === "file"
        ? [{ path: part.path, kind: "file" as const, ref: `#${part.name}` }]
        : [],
    );
    useTranscript.getState().localUser(target, text, images, attachments);
  }
  ensureListed(target);
  // 自己发消息才上提；后台输出与标题生成不动手动顺序，避免列表自己跳。
  useSessionMeta.getState().bumpSession(target);
  await ownPrompt(target, async (reportError) => {
    try {
      await rpc.call<PromptResult>("session/prompt", {
        session_id: target,
        input,
        ...(options.mode ? { mode: options.mode } : {}),
      });
    } catch (error) {
      reportError(t("act.send_failed", { error: errorText(error) }));
    }
  });
}

/** 接着现有上下文继续跑：不追加用户消息，上一轮没跑完时 core 会先剪掉半截回合。 */
export async function retrySession(sessionId: string): Promise<void> {
  if (useUi.getState().skillsWorking) {
    toast(t("act.skills_busy_retry"));
    return;
  }
  await ownPrompt(sessionId, async (reportError) => {
    try {
      await rpc.call<PromptResult>("session/retry", { session_id: sessionId });
    } catch (error) {
      reportError(t("act.retry_failed", { error: errorText(error) }));
    }
  });
}

/**
 * 重新作答：core 把该 ask 调用截回未回答状态、按原参数重新弹出提问卡片
 * （本调用会挂起直到作答收场）。答案落库后接着 `session/retry` 让模型带着
 * 新答案续跑；用户再次跳过/取消时按「未回答」落库，同样续跑交给模型。
 */
export async function reanswerAsk(sessionId: string, toolCallId: string): Promise<void> {
  await ownPrompt(sessionId, async (reportError) => {
    try {
      await rpc.call<SessionLoadResult>("session/reask", {
        session_id: sessionId,
        tool_call_id: toolCallId,
        max_entries: 0,
        omit_auxiliary: true,
      });
      await reopenWith(sessionId);
      await rpc.call<PromptResult>("session/retry", { session_id: sessionId });
    } catch (error) {
      reportError(t("act.reask_failed", { error: errorText(error) }));
    }
  });
}

/**
 * 手动执行 Bash：`!cmd` 写入 agent 上下文，`!!cmd` 只在界面显示。
 * 输出由 bash_started / tool_finished 事件落进转写。
 */
export async function runBash(
  sessionId: string,
  command: string,
  excludeFromContext: boolean,
): Promise<void> {
  let target: string;
  try {
    target = await materialize(sessionId);
  } catch (error) {
    useTranscript
      .getState()
      .localStatus(sessionId, "error", t("act.create_failed", { error: errorText(error) }));
    return;
  }
  ensureListed(target);
  try {
    await rpc.call<BashResult>("session/bash", {
      session_id: target,
      command: { command, exclude_from_context: excludeFromContext },
    });
  } catch (error) {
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
 * 审批计划：`execute_new_session` 切到新会话，core 给出 `auto_prompt` 时立即发出执行提示。
 * 失败时抛出，由调用方决定展示位置。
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
  });
  useTranscript.getState().mutate(sessionId, (view) => {
    const current = view.plans.find((item) => item.plan_id === planId);
    if (current) current.status = action === "reject" ? "rejected" : "approved";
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
  if (result.auto_prompt) {
    void sendPrompt(result.session_id, [{ type: "text", text: result.auto_prompt }]);
  }
}
