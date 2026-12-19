// Composer 斜杠命令：内置命令元数据来自后端注册表（/commands.json，
// 存 useConnection.commands），插件命令经 plugin/list 并入（同名时内置优先）。
// 命令只在整条输入以 `/名字` 开头时生效；不认识的 `/xxx` 按普通提示发送。

import { toast } from "sonner";
import { AUTONOMY } from "@/lib/autonomy";
import {
  type CommandContext,
  conflictToastMessage,
  firstSessionConflict,
  isCommandFlagDisabled,
  slashMatches,
} from "@/lib/command-params";
import { type MsgKey, t } from "@/lib/i18n";
import { pickConfirmPlan } from "@/lib/plan-annotation";
import { applySessionEngine, cycleSessionEngine } from "@/lib/shortcuts";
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
  SkillsCompactAction,
  SwarmViewResult,
} from "@/protocol/types";
import { pauseSession, retrySession, sendPrompt } from "@/store/actions";
import { useBtw } from "@/store/btw";
import { toInput, useComposer } from "@/store/composer";
import { useConnection } from "@/store/connection";
import { openFile } from "@/store/files";
import {
  closeSession,
  compactSkills,
  createQuickSession,
  refreshSideData,
  setSessionAutonomy,
  setSessionGrill,
  setSessionPermission,
  togglePlanMode,
  triggerSessionCompact,
} from "@/store/lifecycle";
import { useMcp } from "@/store/mcp";
import { usePanel } from "@/store/panel";
import { useSessions } from "@/store/sessions";
import { useTranscript } from "@/store/transcript";
import { openSettings, useUi } from "@/store/ui";

const PERMISSION_LABEL: Record<SessionPermission, MsgKey> = {
  full: "perm.full",
  workspace: "perm.workspace",
  workspace_only: "perm.workspace_only",
};
const PERMISSION_MODES: SessionPermission[] = ["full", "workspace", "workspace_only"];
const GRILL_ORDER: GrillIntensity[] = ["off", "quick", "balanced", "deep"];

function parseGrillIntensity(raw: string): GrillIntensity | null {
  const lowered = raw.trim().toLowerCase();
  return GRILL_ORDER.includes(lowered as GrillIntensity) ? (lowered as GrillIntensity) : null;
}

function nextGrillIntensity(current: GrillIntensity | undefined): GrillIntensity {
  const idx = GRILL_ORDER.indexOf(current ?? "off");
  return GRILL_ORDER[(idx + 1) % GRILL_ORDER.length];
}

function parseGrillArgs(args: string): { level: GrillIntensity | null; prompt: string } {
  const trimmed = args.trim();
  if (!trimmed) return { level: null, prompt: "" };
  const match = /^(\S+)(?:\s+([\s\S]*))?$/.exec(trimmed);
  if (!match) return { level: null, prompt: trimmed };
  const level = parseGrillIntensity(match[1]);
  if (!level) return { level: null, prompt: trimmed };
  return { level, prompt: (match[2] ?? "").trim() };
}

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
    rejectNestedCommand: meta.rejectNestedCommand || undefined,
    params: meta.params?.length ? meta.params : undefined,
  };
}

/** 拆出 `/name args`；不是斜杠开头返回 null。 */
export function parseSlash(text: string): { name: string; args: string } | null {
  const match = /^\/([\w-]+)(?:\s+([\s\S]*))?$/.exec(text.trim());
  return match ? { name: match[1], args: (match[2] ?? "").trim() } : null;
}

/** 检测自由文本参数首 token 是否为另一条已注册斜杠命令（忽略路径 `/a/b` 与技能 `/skill:foo`）。 */
export function findNestedCommand(args: string, commands: SlashCommand[]): string | null {
  const first = args.trimStart().split(/\s+/, 1)[0];
  if (!first?.startsWith("/")) return null;
  const name = first.slice(1);
  if (!name || name.includes("/") || name.includes(":")) return null;
  const hit = commands.find((item) => item.name === name || item.aliases?.includes(name));
  return hit ? hit.name : null;
}

/** 提取当前会话的命令门控上下文（与 ComposerBar 共享同一口径）。 */
export function sessionCommandContext(sessionId: string): CommandContext {
  const view = useTranscript.getState().bySession[sessionId];
  const info = view?.info;
  return {
    isDraft: sessionId === "draft-session",
    promptRunning: Boolean(view?.running),
    skillsWorking: Boolean(useUi.getState().skillsWorking),
    swarmActive: Boolean(view?.swarm && view.swarm.phase !== "off"),
    swarmMember: Boolean(info?.agent_preset?.startsWith("swarm-")),
    planActive: Boolean(info?.plan_active),
    goalActive: view?.goal?.phase === "active",
    fusionPending: false,
    autonomy: info?.autonomy,
    permission: info?.permission,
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

export { slashMatches };

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** 执行 `/debuginfo` 或 `/session` 并将结构化结果写入本地 Note 块；每次执行都是对话流中的一份新快照。 */
export async function runInspectionNote(
  sessionId: string,
  command: "debuginfo" | "session",
): Promise<void> {
  const noteId = `${command}-${crypto.randomUUID()}`;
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
        const block = current.blocks.find((item) => item.id === noteId);
        if (block?.kind === "note") {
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
        const block = current.blocks.find((item) => item.id === noteId);
        if (block?.kind === "note") {
          block.loading = false;
          block.text = data.text;
          block.body = { kind: "session-inspect", data };
        }
      });
    }
  } catch (error) {
    const message = t("slash.exec_failed", { name: command, error: errorText(error) });
    useTranscript.getState().mutate(sessionId, (current) => {
      const block = current.blocks.find((item) => item.id === noteId);
      if (block?.kind !== "note") return;
      block.loading = false;
      block.tone = "error";
      block.text = message;
      block.body = { kind: "plain", text: message };
    });
  }
}

/**
 * 执行一条斜杠命令；返回 false 表示不是已知命令（调用方按普通提示发送）。
 * 草稿会话里需要真实会话的命令给出提示而不是静默失败。
 */
export function runSlash(
  sessionId: string,
  text: string,
  commands: SlashCommand[],
  features?: Record<string, boolean>,
): boolean {
  const parsed = parseSlash(text);
  if (!parsed) return false;
  const command = commands.find(
    (item) => item.name === parsed.name || item.aliases?.includes(parsed.name),
  );
  if (!command) return false;
  const { args } = parsed;
  const view = useTranscript.getState().bySession[sessionId];
  const composer = useComposer.getState();
  const ctx = sessionCommandContext(sessionId);

  if (ctx.skillsWorking) {
    toast(t("slash.skills_busy"));
    return true;
  }
  if (isCommandFlagDisabled(command, features)) {
    toast(t("slash.flag_disabled", { name: command.name, flag: command.flag ?? "" }));
    return true;
  }
  if (command.needsSession && sessionId === "draft-session") {
    toast(
      !command.plugin && command.name === "compact"
        ? t("slash.compact_empty")
        : t("slash.needs_session", { name: command.name }),
    );
    return true;
  }
  if (command.availableDuringTask === false && view?.running) {
    toast(t("slash.running", { name: command.name }));
    return true;
  }
  const commandConflict = firstSessionConflict(command.conflicts, ctx, {
    allowExitPlan:
      (!command.plugin && command.name === "plan" && !args) ||
      (!command.plugin && command.name === "grill" && args.trim().toLowerCase() === "off"),
  });
  if (commandConflict) {
    toast(conflictToastMessage(command.name, commandConflict));
    return true;
  }
  if (!command.plugin && command.usage?.startsWith("<") && !args) {
    toast(t("slash.usage", { usage: `/${command.name} ${command.usage}` }));
    return true;
  }
  // `/goal edit` 缺少新目标原文时保留草稿，避免用户输入被清空。
  if (!command.plugin && command.name === "goal" && args.trim() === "edit") {
    toast(t("slash.usage", { usage: "/goal edit <objective>" }));
    return true;
  }
  // 校验子命令 / 自由文本分支的冲突与运行态门控（如 `/goal <obj>`、`/goal resume`、`/swarm <task>`）。
  const rootParam = command.params?.[0];
  if (args && rootParam) {
    const firstToken = args.trim().split(/\s+/, 1)[0];
    const matchedChoice = rootParam.choices?.find((choice) => choice.value === firstToken);
    if (matchedChoice) {
      if (matchedChoice.availableDuringTask === false && view?.running) {
        toast(t("slash.running", { name: `${command.name} ${matchedChoice.value}` }));
        return true;
      }
      const subConflict = firstSessionConflict(matchedChoice.conflicts, ctx);
      if (subConflict) {
        toast(conflictToastMessage(`${command.name} ${matchedChoice.value}`, subConflict));
        return true;
      }
    } else if (rootParam.acceptsText || rootParam.kind === "text") {
      if (rootParam.textAvailableDuringTask === false && view?.running) {
        toast(
          !command.plugin && command.name === "swarm"
            ? t("sw.idle")
            : t("slash.running", { name: command.name }),
        );
        return true;
      }
      const textConflict = firstSessionConflict(rootParam.textConflicts, ctx);
      if (textConflict) {
        toast(conflictToastMessage(command.name, textConflict));
        return true;
      }
    }
  }
  if (command.rejectNestedCommand && args) {
    const trimmedArgs = args.trim();
    const editMatch =
      !command.plugin && command.name === "goal" ? /^edit\s+([\s\S]+)$/.exec(trimmedArgs) : null;
    const grillTarget =
      !command.plugin && command.name === "grill" ? parseGrillArgs(trimmedArgs).prompt : null;
    const nested = findNestedCommand(
      editMatch ? editMatch[1] : (grillTarget ?? trimmedArgs),
      commands,
    );
    if (nested) {
      toast(t("slash.nested_command", { name: command.name, nested }));
      return true;
    }
  }
  if (!command.plugin && command.name === "grill") {
    const parsedGrill = parseGrillArgs(args);
    const planActive = Boolean(view?.info.plan_active);
    if (parsedGrill.prompt && view?.running) {
      toast(t("slash.running", { name: command.name }));
      return true;
    }
    if (!parsedGrill.prompt && view?.running) {
      const target =
        parsedGrill.level ?? (planActive ? nextGrillIntensity(view?.info.grill) : "balanced");
      if (target !== "off" && !planActive) {
        toast(t("slash.running", { name: command.name }));
        return true;
      }
    }
  }
  if (
    !command.plugin &&
    command.name === "swarm" &&
    args &&
    args !== "off" &&
    (view?.running || view?.readOnly)
  ) {
    toast(t("sw.idle"));
    return true;
  }
  composer.clearDraft(sessionId);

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
              id: `plugin-${crypto.randomUUID()}`,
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
    case "session": {
      if (args) {
        toast(t("slash.usage", { usage: `/${command.name}` }));
        break;
      }
      void runInspectionNote(sessionId, command.name);
      break;
    }
    case "compact-skills": {
      const normalized = args.split(/\s+/).filter(Boolean).join(" ");
      const action: SkillsCompactAction | undefined = (
        {
          "": "missing",
          compact: "missing",
          force: "force",
          cleanup: "cleanup",
          "cleanup all": "clear",
        } as Record<string, SkillsCompactAction>
      )[normalized];
      if (!action) {
        toast.error(
          t("slash.usage", { usage: "/compact-skills [compact | force | cleanup [all]]" }),
        );
        break;
      }
      // 请求中的结果/错误由行内状态显示；这里只提示启动前被拒绝的情况。
      void compactSkills(sessionId, action).catch((error) => toast.error(errorText(error)));
      break;
    }
    case "new":
      createQuickSession(view?.info.cwd);
      break;
    case "resume":
      useUi.getState().set({ palette: true });
      break;
    case "close":
      // 与标签关闭同一套：运行中先 cancel 等收尾，再 unload 放租约、关标签。
      void closeSession(sessionId).catch((error) =>
        toast.error(t("slash.close_failed", { error: errorText(error) })),
      );
      break;
    case "plan": {
      if (args) {
        void sendPrompt(sessionId, toInput(args, [], []), { enterPlan: true });
        break;
      }
      const active = !view?.info.plan_active;
      void togglePlanMode(sessionId, active)
        .then(() => {
          toast(active ? t("slash.plan_on") : t("slash.plan_off"));
        })
        .catch((error) => toast.error(t("slash.plan_failed", { error: errorText(error) })));
      break;
    }
    case "grill": {
      const { level, prompt } = parseGrillArgs(args);
      if (prompt) {
        const intensity = level ?? "balanced";
        void sendPrompt(sessionId, toInput(prompt, [], []), {
          enterPlan: intensity !== "off",
          grill: intensity,
        });
        break;
      }
      const planActive = Boolean(view?.info.plan_active);
      const target = level ?? (planActive ? nextGrillIntensity(view?.info.grill) : "balanced");
      const needEnterPlan = target !== "off" && !planActive && sessionId !== "draft-session";
      void (async () => {
        if (needEnterPlan) {
          await togglePlanMode(sessionId, true);
        }
        await setSessionGrill(sessionId, target);
        toast(
          t("slash.grill_set", {
            level: t(`grill.level.${target}` as MsgKey),
          }),
        );
      })().catch((error) => toast.error(t("slash.grill_failed", { error: errorText(error) })));
      break;
    }
    case "confirm-plan": {
      const plan = pickConfirmPlan(view?.plans);
      if (!plan) {
        toast(t("slash.no_plan"));
        break;
      }
      openFile(sessionId, { kind: "resource", uri: plan.path }, { pin: true });
      break;
    }
    case "autonomy": {
      const index = AUTONOMY.findIndex((item) => item.id === view?.info.autonomy);
      const next = args
        ? AUTONOMY.find((item) => item.id === args)
        : AUTONOMY[(index + 1) % AUTONOMY.length];
      if (!next) {
        toast(t("slash.usage", { usage: `/autonomy ${command.usage}` }));
        break;
      }
      void setSessionAutonomy(sessionId, next.id)
        .then(() =>
          toast(t("slash.autonomy_set", { label: t(next.label) }), {
            description: t(next.description),
          }),
        )
        .catch((error) => toast.error(t("slash.autonomy_failed", { error: errorText(error) })));
      break;
    }
    case "permission": {
      const rest = args.trim().toLowerCase();
      if (rest === "") {
        const current =
          (sessionId === "draft-session"
            ? useSessions.getState().draftSession?.permission
            : view?.info.permission) ?? "full";
        toast(
          t("slash.perm_current", {
            label: t(PERMISSION_LABEL[current]),
          }),
          {
            description: t("slash.usage", { usage: `/permission ${command.usage}` }),
          },
        );
        break;
      }
      if (rest === "clear") {
        if (sessionId === "draft-session" || !view?.info.permission) {
          toast(t("slash.perm_none"));
          break;
        }
        void setSessionPermission(sessionId, view.info.permission, true)
          .then(() => toast(t("slash.perm_cleared")))
          .catch((error) => toast.error(t("slash.perm_clear_failed", { error: errorText(error) })));
        break;
      }
      const mode = rest === "workspace-only" ? "workspace_only" : rest;
      if (!PERMISSION_MODES.includes(mode as SessionPermission)) {
        toast(t("slash.usage", { usage: `/permission ${command.usage}` }));
        break;
      }
      void setSessionPermission(sessionId, mode as SessionPermission)
        .then(() =>
          toast(t("slash.perm_set", { label: t(PERMISSION_LABEL[mode as SessionPermission]) })),
        )
        .catch((error) => toast.error(t("slash.perm_failed", { error: errorText(error) })));
      break;
    }
    case "ask":
      if (view?.running) {
        composer.pushPending(sessionId, {
          key: crypto.randomUUID(),
          kind: "queue",
          text: args,
          images: [],
          files: [],
          mode: "ask",
        });
      } else {
        void sendPrompt(sessionId, toInput(args, [], []), { mode: "ask" });
      }
      break;
    case "pause":
      void pauseSession(sessionId)
        .then((result) => {
          const any = result.paused_prompt || result.paused_agents > 0;
          if (!any) {
            toast(t("slash.nothing_to_pause"));
            return;
          }
          useTranscript.getState().mutate(sessionId, (current) => {
            current.recoverable = {
              prompt_suspended: result.paused_prompt,
              suspended_agents: result.paused_agents,
              active_goal: false,
              reason: "user_paused",
            };
          });
          toast.success(
            t("slash.paused", {
              agents: result.paused_agents,
            }),
          );
        })
        .catch((error) => toast.error(t("slash.pause_failed", { error: errorText(error) })));
      break;
    case "retry":
      void retrySession(sessionId);
      break;
    case "compact":
      void triggerSessionCompact(sessionId, args);
      break;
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
      if (args && args !== "off") {
        void sendPrompt(sessionId, toInput(args, [], []), { swarm: true });
        break;
      }
      usePanel.getState().openTab(sessionId, { kind: "swarm" }, { preview: false });
      if (args === "off" && sessionId !== "draft-session") {
        void rpc
          .call<SwarmViewResult>("swarm/view", { session_id: sessionId })
          .then(({ board, read_only }) => {
            if (!board || board.summary.phase === "off") return;
            if (read_only) {
              toast(t("sw.readonly"));
              return;
            }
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
    case "goal": {
      // 与 cli/tui 同一套解析：空=查看，edit <objective> 改原文，其余整段当新目标建。
      const rest = args.trim();
      const action = ((): GoalAction | null => {
        if (rest === "") return { action: "show" };
        if (rest === "clear") return { action: "clear" };
        if (rest === "pause") return { action: "pause" };
        if (rest === "resume") return { action: "resume" };
        if (rest === "edit") return null;
        const edit = rest.match(/^edit\s+(.+)$/s);
        if (edit) return { action: "edit", objective: edit[1].trim() };
        return { action: "create", objective: rest };
      })();
      if (!action) {
        toast(t("slash.usage", { usage: "/goal edit <objective>" }));
        break;
      }
      void rpc
        .call<SessionGoalResult>("session/goal", {
          session_id: sessionId,
          action,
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
          useTranscript.getState().mutate(sessionId, (view) => {
            view.goal = goal;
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
      const rest = args.trim();
      if (rest === "") {
        useUi.getState().set({ statusPopover: { sessionId, kind: "usage" } });
      } else if (rest === "pricing") {
        openSettings("pricing");
      } else if (rest === "refresh" || rest.startsWith("refresh ")) {
        const source = rest.slice("refresh".length).trim() || undefined;
        void useConnection
          .getState()
          .refreshPricing(source)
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
      } else {
        toast(t("slash.usage", { usage: `/usage ${command.usage}` }));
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
      const rest = args.trim();
      const cwd = view?.info.cwd;
      if (rest === "") {
        void useMcp
          .getState()
          .refresh(sessionId !== "draft-session" ? { sessionId, cwd } : { cwd })
          .catch(() => undefined);
        useUi.getState().set({ statusPopover: { sessionId, kind: "mcp" } });
      } else if (rest === "reconnect" || rest.startsWith("reconnect ")) {
        const server = rest.slice("reconnect".length).trim() || undefined;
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
      } else {
        toast(t("slash.usage", { usage: `/mcp ${command.usage}` }));
      }
      break;
    }
    case "plugins": {
      const rest = args.trim();
      if (rest === "reload") {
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
      } else if (rest === "") {
        openSettings("plugins");
      } else {
        toast(t("slash.usage", { usage: `/plugins ${command.usage}` }));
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
  }
  return true;
}
