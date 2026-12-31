import { enqueue } from "@/store/queue";
// Composer 斜杠命令：内置命令元数据来自后端注册表（/commands.json，
// 存 useConnection.commands），插件命令经 plugin/list 并入（同名时内置优先）。
// 命令只在整条输入以 `/名字` 开头时生效；不认识的 `/xxx` 按普通提示发送。

import { toast } from "sonner";
import { AUTONOMY } from "@/lib/autonomy";
import {
  type CommandContext,
  findNestedCommand,
  PERMISSION_LABEL,
  resolveCommandInvocation,
  slashMatches,
} from "@/lib/command-params";
import { type MsgKey, t } from "@/lib/i18n";
import { pickConfirmPlan } from "@/lib/plan-annotation";
import { randomId } from "@/lib/random-id";
import { applySessionEngine, cycleSessionEngine } from "@/lib/shortcuts";
import { findNote } from "@/lib/transcript-notes";
import { rpc } from "@/protocol/client";
import type {
  CommandExecutionKind,
  CommandMeta,
  CommandParamMeta,
  GoalAction,
  GrillIntensity,
  PluginRunCommandResult,
  SessionConflictTag,
  SessionDebugInfoResult,
  SessionExportResult,
  SessionGoalResult,
  SessionInspectResult,
  SessionPermission,
  SessionRequirementTag,
  SkillsCompactAction,
  SwarmViewResult,
} from "@/protocol/types";
import { retrySession, sendPrompt } from "@/store/actions";
import { useBtw } from "@/store/btw";
import {
  type Attachment,
  type ComposerFile,
  type Draft,
  stashSubmittedDraft,
  toInput,
  useComposer,
} from "@/store/composer";
import { useConnection } from "@/store/connection";
import { openFile } from "@/store/files";
import {
  closeSession,
  compactSkills,
  createQuickSession,
  forkSession,
  refreshSideData,
  setSessionAutonomy,
  setSessionGrill,
  setSessionPermission,
  shakeMedia,
  togglePlanMode,
  triggerSessionCompact,
} from "@/store/lifecycle";
import { useMcp } from "@/store/mcp";
import { usePanel } from "@/store/panel";
import { draftPermission, permissionKey, usePermissions } from "@/store/permissions";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { controlTurbo, openTurbo } from "@/store/turbo";
import { openSettings, useUi } from "@/store/ui";

const GRILL_ORDER: GrillIntensity[] = ["off", "quick", "balanced", "deep"];

function nextGrillIntensity(current: GrillIntensity | undefined): GrillIntensity {
  const idx = GRILL_ORDER.indexOf(current ?? "off");
  return GRILL_ORDER[(idx + 1) % GRILL_ORDER.length];
}

export type SlashAttachments = {
  images: Attachment[];
  files: ComposerFile[];
  /** 提交后仍留在草稿框的未引用附件。 */
  keepDraft: Draft;
  /** 发送失败时用于恢复的完整原草稿。 */
  sentDraft: Draft;
};

export type SlashCommand = {
  name: string;
  description: string;
  /** 需要参数时的用法提示；有值时选中只补全命令，不立即执行。 */
  usage?: string;
  /** 主名之外的触发名；命中别名时仍按主名分派。 */
  aliases?: string[];
  /** 分组的机器键（session/mode/context/agents/plugins/ui）。 */
  group?: string;
  /** 命令执行语义分类。 */
  execution?: CommandExecutionKind;
  /** 依赖的特性键；`features[flag] === false` 时不出补全、执行被拒。 */
  flag?: string;
  /** 草稿会话（core 里还不存在）不可用。 */
  needsSession?: boolean;
  /** 生成中可执行；false 时运行中给出提示。 */
  availableDuringTask?: boolean;
  /** 会话级模式冲突标签。 */
  conflicts?: SessionConflictTag[];
  /** 会话级正向状态前提标签。 */
  requires?: SessionRequirementTag[];
  /** 是否拒绝参数首 token 为其他已注册斜杠命令。 */
  rejectNestedCommand?: boolean;
  /** 结构化参数定义；插件命令无此字段时退回 `usage`。 */
  params?: CommandParamMeta[];
  plugin?: string;
};

/** 后端 `CommandMeta` → 前端命令项。 */
export function fromMeta(meta: CommandMeta): SlashCommand {
  return {
    name: meta.name,
    description: meta.description,
    usage: meta.usage || undefined,
    aliases: meta.aliases,
    group: meta.group,
    execution: meta.execution,
    flag: meta.flag,
    needsSession: meta.needsSession,
    availableDuringTask: meta.availableDuringTask,
    conflicts: meta.conflicts?.length ? meta.conflicts : undefined,
    requires: meta.requires?.length ? meta.requires : undefined,
    rejectNestedCommand: meta.rejectNestedCommand || undefined,
    params: meta.params?.length ? meta.params : undefined,
  };
}

/** 拆出 `/name args`；不是斜杠开头返回 null。 */
export function parseSlash(text: string): { name: string; args: string } | null {
  const match = /^\/([\w-]+)(?:\s+([\s\S]*))?$/.exec(text.trim());
  return match ? { name: match[1], args: (match[2] ?? "").trim() } : null;
}

/** 提取当前会话的命令门控上下文（与 ComposerBar 共享同一口径）。 */
export function sessionCommandContext(sessionId: string): CommandContext {
  const isDraft = sessionId === "draft-session";
  const view = useTranscript.getState().bySession[sessionId];
  const info = view?.info;
  const draft = isDraft ? useSessions.getState().draftSession : undefined;
  const policy = usePermissions.getState().byKey[permissionKey(sessionId, draft?.cwd)]?.options;
  const swarm = view?.swarm;
  const swarmPresent = Boolean(swarm);
  const swarmActive = Boolean(swarm && swarm.phase !== "off");
  const swarmStale = Boolean(
    swarm &&
      (swarm.phase === "pending" ||
        swarm.phase === "planning" ||
        (swarm.phase !== "off" && swarm.paused)),
  );
  const planActive = Boolean(isDraft ? (draft?.plan ?? info?.plan_active) : info?.plan_active);
  const grill = (isDraft ? (draft?.grill ?? info?.grill) : info?.grill) ?? "off";
  const grillActive = planActive && grill !== "off";
  const goal = view?.goal;
  const goalExists = Boolean(goal);
  const goalActive = goal?.phase === "active";
  const goalUnfinished = Boolean(goal && goal.phase !== "complete");
  const goalResumable = goal?.phase === "paused" || goal?.phase === "blocked";
  const activeAgents = Boolean(
    view?.agents &&
      Object.values(view.agents).some(
        (agent) => agent.status === "running" || agent.status === "queued",
      ),
  );
  return {
    isDraft,
    promptRunning: Boolean(view?.running || view?.mainOperationId || view?.activeOperationId),
    skillsWorking: Boolean(useUi.getState().skillsWorking),
    readOnly: Boolean(view?.readOnly),
    swarmActive,
    swarmPresent,
    swarmMember: Boolean(info?.agent_preset?.startsWith("swarm-")),
    swarmStale,
    planActive,
    planPresent: Boolean(pickConfirmPlan(view?.plans)),
    grill,
    grillActive,
    goalExists,
    goalActive,
    goalUnfinished,
    goalResumable,
    fusionPending: Boolean(view?.fusionPending),
    engineLocked: Boolean(info?.engine_locked),
    activeWork: Boolean(
      view?.running || view?.mainOperationId || view?.activeOperationId || activeAgents,
    ),
    autonomy: isDraft ? (draft?.autonomy ?? info?.autonomy) : info?.autonomy,
    permission: isDraft ? draftPermission(draft, policy) : info?.permission,
    permissionModes:
      policy?.modes.filter((option) => option.available).map((option) => option.mode) ?? [],
  };
}

/** 已知命令首 token 的范围；未知命令保持普通文本。 */
export function commandToken(
  text: string,
  commands: SlashCommand[],
): { start: number; end: number } | null {
  const parsed = parseSlash(text);
  if (
    !parsed ||
    !commands.some((item) => item.name === parsed.name || item.aliases?.includes(parsed.name))
  )
    return null;
  const start = text.length - text.trimStart().length;
  return { start, end: start + parsed.name.length + 1 };
}

export { findNestedCommand, slashMatches };

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 执行 `/debuginfo` 或 `/session` 并将结构化结果写入本地 Note 块；每次执行都是对话流中的一份新快照。 */
export async function runInspectionNote(
  sessionId: string,
  command: "debuginfo" | "session",
): Promise<void> {
  const noteId = `${command}-${randomId()}`;
  useTranscript.getState().mutate(sessionId, (current) => {
    current.blocks.push({
      kind: "note",
      id: noteId,
      command: `/${command}`,
      tone: "info",
      text: "",
      atMs: Date.now(),
      loading: true,
    });
  });
  try {
    if (command === "debuginfo") {
      const data = await rpc.call<SessionDebugInfoResult>("session/debug_info", {
        session_id: sessionId,
      });
      useTranscript.getState().mutate(sessionId, (current) => {
        const block = findNote(current, noteId);
        if (block) {
          block.loading = false;
          block.text = data.text;
          block.body = { kind: "debug-info", data };
        }
      });
    } else {
      const data = await rpc.call<SessionInspectResult>("session/inspect", {
        session_id: sessionId,
      });
      useTranscript.getState().mutate(sessionId, (current) => {
        const block = findNote(current, noteId);
        if (block) {
          block.loading = false;
          block.text = data.text;
          block.body = { kind: "session-inspect", data };
        }
      });
    }
  } catch (error) {
    const message = t("slash.exec_failed", { name: command, error: errorText(error) });
    useTranscript.getState().mutate(sessionId, (current) => {
      const block = findNote(current, noteId);
      if (!block) return;
      block.loading = false;
      block.tone = "error";
      block.text = message;
      block.body = { kind: "plain", text: message };
    });
  }
}

/**
 * 执行一条斜杠命令；返回 false 表示不是已知命令（调用方按普通提示发送）。
 *
 * 所有门控、前提、冲突、尾参合法性与附件兼容性校验均在清空草稿前完成，
 * 任一校验失败都原地提示并保留用户输入，不产生任何半提交副作用。
 */
export function runSlash(
  sessionId: string,
  text: string,
  commands: SlashCommand[],
  features?: Record<string, boolean>,
  attachments?: SlashAttachments,
  options?: { preserveDraft?: boolean; onSubmit?: (text: string) => void },
): boolean {
  const view = useTranscript.getState().bySession[sessionId];
  const composer = useComposer.getState();
  const ctx = sessionCommandContext(sessionId);
  const sendingImages = attachments?.images ?? [];
  const sendingFiles = attachments?.files ?? [];
  const hasAttachments = sendingImages.length > 0 || sendingFiles.length > 0;

  const invocation = resolveCommandInvocation(text, commands, ctx, features, { hasAttachments });
  if (!invocation) return false;
  if (invocation.command.name === "boost" && !invocation.command.plugin && view?.boost?.suspended) {
    useTranscript.getState().mutate(sessionId, (current) => {
      current.boostDismissed = false;
    });
    toast(t("boost.suspended"));
    return true;
  }
  if (invocation.errorToast) {
    toast(invocation.errorToast);
    return true;
  }

  const { command, rawArgs: args } = invocation;

  // 无 `params` 元数据时对内置子命令参数做回退校验（确保在清空草稿之前拦截错误输入）。
  let skillsAction: SkillsCompactAction | undefined;
  let autonomyNext: (typeof AUTONOMY)[number] | undefined;
  let permissionAction:
    | { kind: "show" }
    | { kind: "clear" }
    | { kind: "set"; mode: SessionPermission }
    | undefined;
  let goalAction: GoalAction | undefined;
  let usageAction:
    | { kind: "show" }
    | { kind: "pricing" }
    | { kind: "refresh"; source?: string }
    | undefined;
  let mcpAction: { kind: "show" } | { kind: "reconnect"; server?: string } | undefined;
  let pluginsAction: "open" | "reload" | undefined;

  if (!command.plugin) {
    switch (command.name) {
      case "compact-skills": {
        const normalized = args.split(/\s+/).filter(Boolean).join(" ");
        skillsAction = (
          {
            "": "missing",
            compact: "missing",
            force: "force",
            cleanup: "cleanup",
            "cleanup all": "clear",
          } as Record<string, SkillsCompactAction>
        )[normalized];
        if (!skillsAction) {
          toast.error(
            t("slash.usage", { usage: "/compact-skills [compact | force | cleanup [all]]" }),
          );
          return true;
        }
        break;
      }
      case "confirm-plan": {
        if (!pickConfirmPlan(view?.plans)) {
          toast(t("slash.no_plan"));
          return true;
        }
        break;
      }
      case "autonomy": {
        const index = AUTONOMY.findIndex((item) => item.id === ctx.autonomy);
        autonomyNext = args
          ? AUTONOMY.find((item) => item.id === args)
          : AUTONOMY[(index + 1) % AUTONOMY.length];
        if (!autonomyNext) {
          toast(t("slash.usage", { usage: `/autonomy ${command.usage ?? ""}`.trim() }));
          return true;
        }
        break;
      }
      case "permission": {
        const rest = args.toLowerCase();
        if (rest === "") {
          permissionAction = { kind: "show" };
        } else if (rest === "clear") {
          if (sessionId === "draft-session" || !view?.info.permission) {
            toast(t("slash.perm_none"));
            return true;
          }
          permissionAction = { kind: "clear" };
        } else {
          const mode = rest === "workspace-only" ? "workspace_only" : rest;
          if (!Object.hasOwn(PERMISSION_LABEL, mode)) {
            toast(t("slash.usage", { usage: `/permission ${command.usage ?? ""}`.trim() }));
            return true;
          }
          permissionAction = { kind: "set", mode: mode as SessionPermission };
        }
        break;
      }
      case "goal": {
        const sub = invocation.choicePath[0];
        if (invocation.branchKind === "default") {
          goalAction = { action: "show" };
        } else if (sub === "clear") {
          goalAction = { action: "clear" };
        } else if (sub === "pause") {
          goalAction = { action: "pause" };
        } else if (sub === "resume") {
          goalAction = { action: "resume" };
        } else if (sub === "edit") {
          if (!invocation.trailingText) {
            toast(t("slash.usage", { usage: "/goal edit <objective>" }));
            return true;
          }
          goalAction = { action: "edit", objective: invocation.trailingText };
        } else {
          const objective = invocation.trailingText || args;
          if (!objective.trim()) {
            toast(t("slash.usage", { usage: "/goal <objective>" }));
            return true;
          }
          goalAction = { action: "create", objective };
        }
        break;
      }
      case "usage": {
        const rest = args.trim();
        if (rest === "") {
          usageAction = { kind: "show" };
        } else if (rest === "pricing") {
          usageAction = { kind: "pricing" };
        } else if (rest === "refresh" || rest.startsWith("refresh ")) {
          usageAction = {
            kind: "refresh",
            source: rest.slice("refresh".length).trim() || undefined,
          };
        } else {
          toast(t("slash.usage", { usage: `/usage ${command.usage ?? ""}`.trim() }));
          return true;
        }
        break;
      }
      case "mcp": {
        const rest = args.trim();
        if (rest === "") {
          mcpAction = { kind: "show" };
        } else if (rest === "reconnect" || rest.startsWith("reconnect ")) {
          mcpAction = {
            kind: "reconnect",
            server: rest.slice("reconnect".length).trim() || undefined,
          };
        } else {
          toast(t("slash.usage", { usage: `/mcp ${command.usage ?? ""}`.trim() }));
          return true;
        }
        break;
      }
      case "plugins": {
        const rest = args.trim();
        if (rest === "") {
          pluginsAction = "open";
        } else if (rest === "reload") {
          pluginsAction = "reload";
        } else {
          toast(t("slash.usage", { usage: `/plugins ${command.usage ?? ""}`.trim() }));
          return true;
        }
        break;
      }
    }
  }

  // 所有前置校验通过后再清理草稿，避免任何错误清空用户输入；
  // 就地触发的只读/切换类命令（preserveDraft）保留原草稿与附件不动。
  // 校验失败和旁路问答不进入主输入历史。
  if (command.name !== "btw") options?.onSubmit?.(text);
  const target = view?.mainOperationId ?? view?.activeOperationId;
  if (command.name === "ask" && (view?.running || target)) {
    void enqueue(
      sessionId,
      target,
      { input: toInput(invocation.promptText, sendingImages, sendingFiles), mode: "ask" },
      options?.preserveDraft ? undefined : composer.drafts[sessionId],
    );
    return true;
  }
  if (!options?.preserveDraft) {
    if (attachments) {
      composer.restore(sessionId, attachments.keepDraft);
    } else {
      composer.clearDraft(sessionId);
    }
  }

  const uploads = sendingFiles.filter((file) => !file.path);
  const uploadOpts =
    attachments && uploads.length > 0
      ? { uploads: { files: uploads, draft: attachments.sentDraft } }
      : {};

  if (command.plugin) {
    void rpc
      .call<PluginRunCommandResult>("plugin/run_command", {
        session_id: sessionId,
        name: command.name,
        args,
      })
      .then((result) => {
        const output = result.text.trim();
        const hasView = Boolean(useTranscript.getState().bySession[sessionId]);
        if (output && hasView && (output.includes("\n") || output.length > 100)) {
          useTranscript.getState().mutate(sessionId, (current) => {
            current.blocks.push({
              kind: "note",
              id: `plugin-${randomId()}`,
              command: `/${command.name}`,
              tone: "info",
              text: output,
              atMs: Date.now(),
              body: { kind: "markdown", text: output },
            });
          });
          return;
        }
        toast(`/${command.name}`, {
          description: output || t("slash.done"),
          duration: output ? 6000 : 3000,
        });
      })
      .catch((error) =>
        toast.error(t("slash.exec_failed", { name: command.name, error: errorText(error) })),
      );
    return true;
  }

  switch (command.name) {
    case "export": {
      void rpc
        .call<SessionExportResult>("session/export", {
          session_id: sessionId,
          ...(args ? { path: args } : {}),
        })
        .then((result) => {
          if (result.content == null) {
            toast.success(t("slash.export_saved", { path: result.path }));
            return;
          }
          const url = URL.createObjectURL(
            new Blob([result.content], { type: "text/markdown;charset=utf-8" }),
          );
          const link = document.createElement("a");
          link.href = url;
          link.download = result.path.split(/[\\/]/).pop() || "moc-export.md";
          document.body.appendChild(link);
          try {
            link.click();
          } finally {
            link.remove();
            setTimeout(() => URL.revokeObjectURL(url), 1000);
          }
          toast.success(t("slash.exported", { path: result.path }));
        })
        .catch((error) =>
          toast.error(t("slash.exec_failed", { name: command.name, error: errorText(error) })),
        );
      break;
    }
    case "debuginfo":
    case "session":
      if (command.name === "session" && args === "env") {
        void rpc
          .call<{ generation: number }>("session/environment", { session_id: sessionId })
          .then(({ generation }) =>
            rpc.call("session/environment", { session_id: sessionId, bind_generation: generation }),
          )
          .then(() => toast.success(t("slash.environment_bound")))
          .catch((error) => toast.error(errorText(error)));
        break;
      }
      void runInspectionNote(sessionId, command.name);
      break;
    case "compact-skills":
      // 请求中的结果/错误由行内状态显示；这里只提示启动前被拒绝的情况。
      if (skillsAction) {
        void compactSkills(sessionId, skillsAction).catch((error) => toast.error(errorText(error)));
      }
      break;
    case "new":
      createQuickSession(view?.info.cwd);
      break;
    case "fork":
      void forkSession(sessionId, { title: args || undefined })
        .then(() => {
          toast.success(t("th.forked"));
        })
        .catch((error) => toast.error(t("th.fork_failed", { error: errorText(error) })));
      break;
    case "resume":
      useUi.getState().set({ palette: true });
      break;
    case "close":
      // 只解除当前视图的订阅。
      void closeSession(sessionId).catch((error) =>
        toast.error(t("slash.close_failed", { error: errorText(error) })),
      );
      break;
    case "plan": {
      const submitted = attachments?.sentDraft ?? composer.drafts[sessionId];
      const grill = ctx.planActive ? undefined : submitted?.planGrill;
      const raw = invocation.promptText ?? "";
      const flag = /^--(boost|swarm|turbo|normal)?(?:\s+|$)/.exec(raw);
      const planningStrategy = flag?.[1] as import("@/protocol/types").PlanStrategy | undefined;
      const text = flag ? raw.slice(flag[0].length) : raw;
      if (text || hasAttachments) {
        if (submitted) stashSubmittedDraft(sessionId, submitted);
        void sendPrompt(sessionId, toInput(text, sendingImages, sendingFiles), {
          enterPlan: true,
          planningStrategy,
          grill,
          ...uploadOpts,
        });
        break;
      }
      const active = !!planningStrategy || !ctx.planActive;
      void togglePlanMode(sessionId, active, grill, planningStrategy)
        .then(() => {
          toast(active ? t("slash.plan_on") : t("slash.plan_off"));
        })
        .catch((error) => toast.error(t("slash.plan_failed", { error: errorText(error) })));
      break;
    }
    case "grill": {
      const explicitLevel = (invocation.choicePath[0] as GrillIntensity | undefined) ?? null;
      if (invocation.promptText || hasAttachments) {
        const intensity = explicitLevel ?? "balanced";
        if (attachments) stashSubmittedDraft(sessionId, attachments.sentDraft);
        void sendPrompt(sessionId, toInput(invocation.promptText, sendingImages, sendingFiles), {
          enterPlan: intensity !== "off",
          grill: intensity,
          ...uploadOpts,
        });
        break;
      }
      const planActive = Boolean(ctx.planActive);
      const target = explicitLevel ?? (planActive ? nextGrillIntensity(ctx.grill) : "balanced");
      const needEnterPlan = target !== "off" && !planActive && sessionId !== "draft-session";
      void setSessionGrill(sessionId, target, needEnterPlan)
        .then(() =>
          toast(
            t("slash.grill_set", {
              level: t(`grill.level.${target}` as MsgKey),
            }),
          ),
        )
        .catch((error) => toast.error(t("slash.grill_failed", { error: errorText(error) })));
      break;
    }
    case "confirm-plan": {
      const plan = pickConfirmPlan(view?.plans);
      if (plan) {
        openFile(sessionId, { kind: "resource", uri: plan.path }, { pin: true });
      }
      break;
    }
    case "autonomy": {
      if (!autonomyNext) break;
      const chosen = autonomyNext;
      void setSessionAutonomy(sessionId, chosen.id)
        .then(() =>
          toast(t("slash.autonomy_set", { label: t(chosen.label) }), {
            description: t(chosen.description),
          }),
        )
        .catch((error) => toast.error(t("slash.autonomy_failed", { error: errorText(error) })));
      break;
    }
    case "permission": {
      if (!permissionAction) break;
      if (permissionAction.kind === "show") {
        const current = ctx.permission;
        if (!current || !ctx.permissionModes?.includes(current)) {
          toast(t("perm.unavailable"));
          break;
        }
        toast(
          t("slash.perm_current", {
            label: t(PERMISSION_LABEL[current]),
          }),
          {
            description: t("slash.usage", { usage: `/permission ${command.usage ?? ""}`.trim() }),
          },
        );
      } else if (permissionAction.kind === "clear" && view?.info.permission) {
        void setSessionPermission(sessionId, view.info.permission, true)
          .then(() => toast(t("slash.perm_cleared")))
          .catch((error) => toast.error(t("slash.perm_clear_failed", { error: errorText(error) })));
      } else if (permissionAction.kind === "set") {
        const mode = permissionAction.mode;
        void setSessionPermission(sessionId, mode)
          .then(() => toast(t("slash.perm_set", { label: t(PERMISSION_LABEL[mode]) })))
          .catch((error) => toast.error(t("slash.perm_failed", { error: errorText(error) })));
      }
      break;
    }
    case "turbo": {
      if (invocation.branchKind === "text") {
        const submitted = attachments?.sentDraft ?? composer.drafts[sessionId];
        if (submitted) stashSubmittedDraft(sessionId, submitted);
        void sendPrompt(sessionId, toInput(invocation.promptText, sendingImages, sendingFiles), {
          turbo: true,
          ...uploadOpts,
        });
      } else if (invocation.choicePath[0] === "off") {
        if (view?.turbo) void controlTurbo(sessionId, view.turbo, { kind: "abandon" });
        else toast(t("turbo.empty"));
      } else openTurbo(sessionId);
      break;
    }
    case "boost": {
      const submitted = attachments?.sentDraft ?? composer.drafts[sessionId];
      if (submitted) stashSubmittedDraft(sessionId, submitted);
      void sendPrompt(sessionId, toInput(invocation.promptText, sendingImages, sendingFiles), {
        boost: true,
        ...uploadOpts,
      });
      break;
    }
    case "ask":
      if (attachments) stashSubmittedDraft(sessionId, attachments.sentDraft);
      void sendPrompt(sessionId, toInput(invocation.promptText, sendingImages, sendingFiles), {
        mode: "ask",
        ...uploadOpts,
      });
      break;
    case "retry":
      void retrySession(sessionId);
      break;
    case "shake":
      if (args.trim() !== "media") {
        toast.error(t("slash.usage", { usage: "/shake media" }));
        break;
      }
      void shakeMedia(sessionId).catch((error) => toast.error(errorText(error)));
      break;
    case "compact": {
      const trimmed = args.trim();
      if (!trimmed) {
        void triggerSessionCompact(sessionId);
        break;
      }
      const normalized = trimmed.startsWith("model://")
        ? trimmed.slice("model://".length)
        : trimmed;
      if (!normalized || /\s/.test(normalized)) {
        toast.error(t("slash.usage", { usage: "/compact [provider/model[:level]]" }));
        break;
      }
      void triggerSessionCompact(sessionId, normalized);
      break;
    }
    case "model":
      useUi.getState().set({ modelPicker: sessionId });
      break;
    case "engine":
      cycleSessionEngine(sessionId);
      break;
    case "clm-experimental":
      applySessionEngine(sessionId, "clm_experimental");
      break;
    case "swarm": {
      if (invocation.branchKind === "text") {
        if (attachments) stashSubmittedDraft(sessionId, attachments.sentDraft);
        void sendPrompt(sessionId, toInput(invocation.promptText, sendingImages, sendingFiles), {
          swarm: true,
          ...uploadOpts,
        });
        break;
      }
      if (invocation.choicePath[0] === "off") {
        if (sessionId !== "draft-session") {
          void rpc
            .call<SwarmViewResult>("swarm/view", { session_id: sessionId })
            .then(({ board, read_only }) => {
              if (!board || board.summary.phase === "off") {
                toast(t("slash.requires_swarm_active", { name: "swarm off" }));
                return;
              }
              if (read_only) {
                toast(t("sw.readonly"));
                return;
              }
              usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false });
              return rpc.call("swarm/control", {
                session_id: sessionId,
                swarm_id: board.summary.swarm_id,
                version: board.summary.version,
                action: { type: "off" },
              });
            })
            .catch((error) => toast.error(errorText(error)));
        }
        break;
      }
      usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false });
      break;
    }
    case "goal": {
      if (!goalAction) break;
      if (goalAction.action === "create") {
        if (attachments) stashSubmittedDraft(sessionId, attachments.sentDraft);
        void sendPrompt(
          sessionId,
          toInput(`/goal ${goalAction.objective}`, sendingImages, sendingFiles),
          {
            enterGoal: true,
            ...uploadOpts,
          },
        );
        break;
      }
      void rpc
        .call<SessionGoalResult>("session/goal", {
          session_id: sessionId,
          action: goalAction,
        })
        .then((result) => {
          const goal = result.goal;
          if (!goal) {
            toast(t("slash.goal_none"));
            return;
          }
          const phase =
            goal.phase === "active"
              ? "goal.active"
              : goal.phase === "paused"
                ? "goal.paused"
                : goal.phase === "blocked"
                  ? "goal.blocked"
                  : "goal.done";
          toast(t("slash.goal_title", { objective: goal.objective }), {
            description: t("slash.goal_desc", {
              phase: t(phase as MsgKey),
              rounds: goal.rounds_started,
              armed: t(goal.armed ? "goal.armed" : "goal.halted"),
            }),
          });
          useTranscript.getState().mutate(sessionId, (current) => {
            current.goal = goal;
          });
        })
        .catch((error) => toast.error(t("slash.goal_failed", { error: errorText(error) })));
      break;
    }
    case "btw":
      usePanel.getState().openTab(sessionId, { kind: "btw" }, { preview: false });
      if (!useBtw.getState().ask(sessionId, args)) toast(t("slash.btw_busy"));
      break;
    case "tools":
      useUi.getState().set({ toolsSession: sessionId });
      break;
    case "context":
      useUi.getState().set({ contextDialog: sessionId });
      break;
    case "usage": {
      if (!usageAction) break;
      if (usageAction.kind === "show") {
        useUi.getState().set({ statusPopover: { sessionId, kind: "usage" } });
      } else if (usageAction.kind === "pricing") {
        openSettings("pricing");
      } else {
        void useConnection
          .getState()
          .refreshPricing(usageAction.source)
          .then((status) => {
            toast.success(
              t("slash.pricing_refreshed", {
                matched: status.matched_models,
                total: status.configured_models,
                cached: status.total_models.toLocaleString(),
              }),
            );
          })
          .catch((error) =>
            toast.error(t("slash.pricing_refresh_failed", { error: errorText(error) })),
          );
      }
      break;
    }
    case "agents":
      useUi.getState().set({ statusPopover: { sessionId, kind: "agents" } });
      break;
    case "jobs":
      usePanel.getState().openTab(sessionId, { kind: "jobs" }, { preview: false });
      break;
    case "mcp": {
      if (!mcpAction) break;
      const cwd = view?.info.cwd;
      if (mcpAction.kind === "show") {
        void useMcp
          .getState()
          .refresh(sessionId !== "draft-session" ? { sessionId, cwd } : { cwd })
          .catch(() => undefined);
        useUi.getState().set({ statusPopover: { sessionId, kind: "mcp" } });
      } else {
        const server = mcpAction.server;
        useUi.getState().set({ statusPopover: { sessionId, kind: "mcp" } });
        void useMcp
          .getState()
          .reconnect({ sessionId, cwd, server })
          .then(() => {
            toast.success(
              server
                ? t("slash.mcp_reconnecting_one", { name: server })
                : t("slash.mcp_reconnecting"),
            );
          })
          .catch((error) =>
            toast.error(t("slash.mcp_reconnect_failed", { error: errorText(error) })),
          );
      }
      break;
    }
    case "plugins": {
      if (pluginsAction === "reload") {
        // 草稿会话在 core 里不存在：传空 id，core 按自身工作目录发现插件。
        void rpc
          .call("plugin/reload", {
            session_id: sessionId === "draft-session" ? "" : sessionId,
          })
          .then(() => {
            if (sessionId !== "draft-session") void refreshSideData(sessionId);
            toast.success(t("slash.plugins_reloaded"));
          })
          .catch((error) => toast.error(t("slash.plugins_failed", { error: errorText(error) })));
      } else if (pluginsAction === "open") {
        openSettings("plugins");
      }
      break;
    }
    case "settings":
      openSettings();
      break;
    case "features":
      useUi.getState().set({ features: true });
      break;
    case "help":
      openSettings("shortcuts");
      break;
    case "doctor":
      useUi.getState().set({ doctor: true });
      break;
    case "monitor":
      useUi.getState().set({ monitor: true });
      break;
    case "worktree": {
      const info = useTranscript.getState().bySession[sessionId]?.info;
      const cwd = info?.worktree?.repo_root || info?.cwd || undefined;
      useUi.getState().set({ worktrees: { open: true, cwd } });
      break;
    }
  }
  return true;
}
