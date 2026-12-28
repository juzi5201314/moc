// 统一会话状态解析器：
// 侧栏会话行、折叠工作区组头、左侧 AppRail 徽标、浏览器标题/Favicon 与跨会话桌面通知
// 共用同一套优先级与语义映射，避免多处各自拼接条件导致口径分裂。

import { relativeTime } from "@/lib/format";
import { t as defaultTranslate } from "@/lib/i18n";
import {
  finishReasonKey,
  type SessionInfo,
  type SessionOutcomeStatus,
  type SessionStatusSummary,
  type SessionSwarmStatus,
  type SessionWaitingKind,
} from "@/protocol/types";
import type { DismissedSessionAlerts } from "@/store/session-meta";

export type SessionDisplayKind =
  | "waiting_permission"
  | "waiting_browser"
  | "waiting_ask"
  | "waiting_plan"
  | "failed"
  | "suspended"
  | "stopped_loop"
  | "stopped_max_turns"
  | "stopped_length"
  | "stopped_filtered"
  | "retrying"
  | "rate_limited"
  | "queued"
  | "compacting"
  | "swarm_pending"
  | "swarm_interrupted"
  | "swarm_paused"
  | "swarm_planning"
  | "swarm_working"
  | "swarm_queued"
  | "working"
  | "todo"
  | "cancelled"
  | "locked"
  | "unread"
  | "idle";

export type SessionStatusCategory =
  | "waiting"
  | "error"
  | "warning"
  | "running"
  | "todo"
  | "cancelled"
  | "locked"
  | "unread"
  | "idle";

export type SessionStatusTone = "warn" | "destructive" | "brand" | "muted" | "neutral";

export type ResolvedSessionStatus = {
  kind: SessionDisplayKind;
  category: SessionStatusCategory;
  tone: SessionStatusTone;
  /** 数值越大越优先（用于工作区聚合与全局最高状态裁决）。 */
  priority: number;
  /** 侧栏次行短标签（空闲/未读时为相对时间）。 */
  label: string;
  /** 悬停 Tooltip 补充信息（如报错首行、多待办数量、持锁进程等）。 */
  detail?: string;
  /** 当前终态指纹；已读或手动消隐只作用于当次异常。 */
  outcomeKey?: string;
  /** 当前会话存在的一次性提醒指纹快照（前台已读或右键标完成/Todo 时整体消隐）。 */
  dismissible?: DismissedSessionAlerts;
  /** 是否存在至少一个尚未消隐的一次性提醒（outcome / swarm / plan）。 */
  hasUndismissedAlert: boolean;
  /** 用户是否手动标记了蓝色 Todo。 */
  isTodo: boolean;
  /** 是否正实时阻塞等待人工处理（仅 permission / browser / ask，已读不消）。 */
  isBlocking: boolean;
  /** 是否处于运行/重试/压缩状态。 */
  isRunning: boolean;
  /** 是否处于未消隐的失败或护栏异常停止。 */
  isAbnormal: boolean;
  /** 后台完成但尚未查看。 */
  isUnread: boolean;
  /** 右键菜单「标为已完成」是否会产生实际变化。 */
  canMarkDone: boolean;
  /** 空闲待审计划可通过「标为已完成」转为不执行。 */
  canDismissPlans?: boolean;
};

/** 活跃会话的本地实时补充（与全局 `SessionStatusSummary` 互补，兼顾单测与低延迟切换）。 */
export type ActiveSessionSignals = {
  running?: boolean;
  compacting?: boolean;
  pendingPermissions?: number;
  pendingAsks?: number;
  pendingPlans?: number;
  browserWaiting?: boolean;
  swarm?: SessionSwarmStatus | null;
};

export type ResolveSessionStatusInput = {
  session: SessionInfo;
  summary?: SessionStatusSummary | null;
  active?: boolean;
  local?: ActiveSessionSignals;
  unread?: boolean;
  todo?: boolean;
  dismissedAlerts?: DismissedSessionAlerts;
  translate?: typeof defaultTranslate;
};

/** 为终态异常/取消生成指纹，区分同一次终态与新终态。 */
export function outcomeKeyOf(summary?: SessionStatusSummary | null): string | undefined {
  if (!summary) return undefined;
  const outcome = summary.last_outcome;
  if (outcome) {
    const reason = outcome.finish_reason ? finishReasonKey(outcome.finish_reason) : "";
    const stamp =
      outcome.operation_id || String(outcome.finished_at_ms ?? summary.updated_at_ms ?? 0);
    return `outcome:${outcome.phase}:${reason}:${stamp}`;
  }
  return undefined;
}

/** 为蜂群一次性提醒态（草案待审 / 中断 / 暂停）生成稳定指纹；非提醒态返回 `undefined`。 */
export function swarmAlertKeyOf(swarm?: SessionSwarmStatus | null): string | undefined {
  if (!swarm || swarm.phase === "off") return undefined;
  const pulse = swarm.pulse;
  const interrupted = pulse?.interrupted ?? 0;
  if (
    swarm.phase === "complete" &&
    (pulse?.working ?? 0) <= 0 &&
    (pulse?.queued ?? 0) <= 0 &&
    interrupted <= 0
  ) {
    return undefined;
  }
  if (swarm.phase === "pending") {
    return `swarm:pending:${pulse?.members ?? 0}`;
  }
  if (interrupted > 0) {
    return `swarm:interrupted:${interrupted}`;
  }
  if (swarm.paused) {
    return "swarm:paused";
  }
  return undefined;
}

function isOutcomeDismissed(
  dismissed: DismissedSessionAlerts | undefined,
  outcome: SessionOutcomeStatus | null | undefined,
  outcomeKey: string | undefined,
  outcomeKind: string | undefined,
  outcomeAtMs: number,
): boolean {
  if (!dismissed?.outcome || !outcomeKey) return false;
  if (dismissed.outcome === outcomeKey) return true;
  // 重启冷扫描回放的终态不含 operation_id；若之前运行期已消隐同类终态且时间戳未前进，保留已读态避免旧提醒复现。
  if (
    !outcome?.operation_id &&
    outcomeKind &&
    dismissed.outcomeKind === outcomeKind &&
    dismissed.outcomeAtMs !== undefined &&
    outcomeAtMs <= dismissed.outcomeAtMs
  ) {
    return true;
  }
  return false;
}

type BlockingWaitingKind = Exclude<SessionWaitingKind, "plan">;

function resolveBlockingWaitingKind(
  summary: SessionStatusSummary | null | undefined,
  active: boolean,
  local?: ActiveSessionSignals,
): { kind: BlockingWaitingKind | null; totalPending: number } {
  const localPerms = active ? (local?.pendingPermissions ?? 0) : 0;
  const localAsks = active ? (local?.pendingAsks ?? 0) : 0;
  const localBrowser = active ? Boolean(local?.browserWaiting) : false;

  const summaryInteractions = summary?.pending_interactions ?? 0;
  const summaryBrowser = Boolean(summary?.browser_waiting);
  const localInteractionCount = localPerms + localAsks;
  const totalPending =
    Math.max(localInteractionCount, summaryInteractions) + (localBrowser || summaryBrowser ? 1 : 0);

  if (localPerms > 0) return { kind: "permission", totalPending };
  if (localBrowser || summaryBrowser) {
    if (summary?.waiting_kind === "permission") return { kind: "permission", totalPending };
    return { kind: "browser", totalPending };
  }
  if (localAsks > 0) {
    if (summary?.waiting_kind === "permission") return { kind: "permission", totalPending };
    return { kind: "ask", totalPending };
  }

  if (
    summary?.waiting_kind === "permission" ||
    summary?.waiting_kind === "browser" ||
    summary?.waiting_kind === "ask"
  ) {
    return { kind: summary.waiting_kind, totalPending };
  }
  if (summary?.state === "waiting_interaction" && summary.waiting_kind !== "plan") {
    return { kind: "ask", totalPending: Math.max(totalPending, 1) };
  }
  return { kind: null, totalPending: 0 };
}

function resolvePendingPlans(
  summary: SessionStatusSummary | null | undefined,
  session: SessionInfo,
  active: boolean,
  local?: ActiveSessionSignals,
): number {
  const rawPlans =
    active && local?.pendingPlans !== undefined
      ? local.pendingPlans
      : (summary?.pending_plans ?? session.pending_plans ?? 0);
  if (rawPlans > 0) return rawPlans;
  // 活跃视图下本地已解决 plan 时，不因滞后的 summary.waiting_kind === "plan" 残留提示。
  if (summary?.waiting_kind === "plan" && !(active && local?.pendingPlans !== undefined)) {
    return 1;
  }
  return 0;
}

function classifyOutcome(
  outcome: SessionOutcomeStatus,
  translate: typeof defaultTranslate,
): {
  kind:
    | "failed"
    | "suspended"
    | "stopped_loop"
    | "stopped_max_turns"
    | "stopped_length"
    | "stopped_filtered"
    | "cancelled";
  category: "error" | "warning" | "cancelled";
  tone: "destructive" | "warn" | "muted";
  priority: number;
  label: string;
  detail?: string;
} | null {
  const reason = outcome.finish_reason ? finishReasonKey(outcome.finish_reason) : "";
  if (reason === "suspended") {
    return {
      kind: "suspended",
      category: "warning",
      tone: "warn",
      priority: 68,
      label: translate("sb.status_suspended"),
      detail: outcome.error ?? undefined,
    };
  }
  if (outcome.phase === "failed" || reason === "error") {
    return {
      kind: "failed",
      category: "error",
      tone: "destructive",
      priority: 70,
      label: translate("sb.status_failed"),
      detail: outcome.error ?? undefined,
    };
  }
  if (reason === "LoopDetected" || reason === "loop_detected") {
    return {
      kind: "stopped_loop",
      category: "warning",
      tone: "warn",
      priority: 65,
      label: translate("sb.status_stopped_loop"),
      detail: outcome.error ?? undefined,
    };
  }
  if (reason === "MaxTurns" || reason === "max_turns") {
    return {
      kind: "stopped_max_turns",
      category: "warning",
      tone: "warn",
      priority: 65,
      label: translate("sb.status_stopped_max_turns"),
      detail: outcome.error ?? undefined,
    };
  }
  if (reason === "Length" || reason === "length") {
    return {
      kind: "stopped_length",
      category: "warning",
      tone: "warn",
      priority: 64,
      label: translate("sb.status_stopped_length"),
      detail: outcome.error ?? undefined,
    };
  }
  if (
    reason === "ContentFilter" ||
    reason === "content_filter" ||
    reason === "Refusal" ||
    reason === "refusal"
  ) {
    return {
      kind: "stopped_filtered",
      category: "warning",
      tone: "warn",
      priority: 64,
      label: translate("sb.status_stopped_filtered"),
      detail: outcome.error ?? undefined,
    };
  }
  if (
    outcome.phase === "cancelled" ||
    reason === "Cancelled" ||
    reason === "cancelled" ||
    reason === "Interrupted" ||
    reason === "interrupted"
  ) {
    return {
      kind: "cancelled",
      category: "cancelled",
      tone: "muted",
      priority: 30,
      label: translate("sb.status_cancelled"),
      detail: outcome.error ?? undefined,
    };
  }
  return null;
}

function resolveActiveSwarm(
  summary: SessionStatusSummary | null | undefined,
  active: boolean,
  local?: ActiveSessionSignals,
): SessionSwarmStatus | null {
  const raw = active && local?.swarm !== undefined ? local.swarm : summary?.swarm;
  if (!raw || raw.phase === "off") return null;
  const pulse = raw.pulse ?? { members: 0, working: 0, queued: 0, interrupted: 0 };
  if (
    raw.phase === "complete" &&
    pulse.working <= 0 &&
    pulse.queued <= 0 &&
    pulse.interrupted <= 0
  ) {
    return null;
  }
  return { phase: raw.phase, paused: Boolean(raw.paused), pulse };
}

function swarmWorkingLabel(swarm: SessionSwarmStatus, translate: typeof defaultTranslate): string {
  const members = swarm.pulse?.members ?? 0;
  const working = swarm.pulse?.working ?? 0;
  if (members > 0) {
    return translate("sb.status_swarm_working", { working, members });
  }
  return translate("sb.status_swarm_running");
}

export function resolveSessionStatus(input: ResolveSessionStatusInput): ResolvedSessionStatus {
  const {
    session,
    summary,
    active = false,
    local,
    unread = false,
    todo = false,
    dismissedAlerts,
    translate = defaultTranslate,
  } = input;

  const localRunning = active && Boolean(local?.running || local?.compacting);
  const isRunning = localRunning || summary?.state === "running";
  const swarm = resolveActiveSwarm(summary, active, local);
  const plans = resolvePendingPlans(summary, session, active, local);

  const outcomeKey = isRunning ? undefined : outcomeKeyOf(summary);
  const outcomeClassified =
    !isRunning && summary?.last_outcome ? classifyOutcome(summary.last_outcome, translate) : null;
  const outcomeAtMs =
    summary?.last_outcome?.finished_at_ms ?? summary?.updated_at_ms ?? session.updated_at_ms ?? 0;
  const outcomeDismissed = isOutcomeDismissed(
    dismissedAlerts,
    summary?.last_outcome,
    outcomeKey,
    outcomeClassified?.kind,
    outcomeAtMs,
  );

  const swarmAlertKey = swarmAlertKeyOf(swarm);
  const swarmDismissed = Boolean(swarmAlertKey && dismissedAlerts?.swarm === swarmAlertKey);

  const planAlertKey = plans > 0 ? `plan:${plans}` : undefined;
  const planDismissed = Boolean(planAlertKey && dismissedAlerts?.plan === planAlertKey);

  const dismissible: DismissedSessionAlerts = {};
  if (outcomeClassified && outcomeKey) {
    dismissible.outcome = outcomeKey;
    dismissible.outcomeKind = outcomeClassified.kind;
    dismissible.outcomeAtMs = outcomeAtMs;
  }
  if (swarmAlertKey) dismissible.swarm = swarmAlertKey;
  if (planAlertKey) dismissible.plan = planAlertKey;
  const activeDismissible =
    dismissible.outcome || dismissible.swarm || dismissible.plan ? dismissible : undefined;
  const hasUndismissedAlert =
    Boolean(outcomeClassified && outcomeKey && !outcomeDismissed) ||
    Boolean(swarmAlertKey && !swarmDismissed) ||
    Boolean(planAlertKey && !planDismissed);

  // P0：实时阻塞等待人工处理（仅 permission / browser / ask，优先级永远高于运行中，且已读不消）
  const { kind: blockingKind, totalPending } = resolveBlockingWaitingKind(summary, active, local);
  if (blockingKind) {
    const extraDetail =
      totalPending > 1 ? translate("sb.pending_more", { n: totalPending - 1 }) : undefined;
    const map: Record<
      BlockingWaitingKind,
      { kind: SessionDisplayKind; priority: number; label: string }
    > = {
      permission: {
        kind: "waiting_permission",
        priority: 100,
        label: translate("sb.status_permission"),
      },
      browser: {
        kind: "waiting_browser",
        priority: 90,
        label: translate("sb.status_browser"),
      },
      ask: {
        kind: "waiting_ask",
        priority: 85,
        label: translate("sb.status_ask"),
      },
    };
    const matched = map[blockingKind];
    return {
      kind: matched.kind,
      category: "waiting",
      tone: "warn",
      priority: matched.priority,
      label: matched.label,
      detail: extraDetail,
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: true,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread || hasUndismissedAlert,
    };
  }

  // P0.5：一次性待审提醒（待审计划 / 蜂群规划草案，未读时高亮提示，访问会话后消隐）
  if (planAlertKey && !planDismissed) {
    const canDismissPlans = !isRunning;
    return {
      kind: "waiting_plan",
      category: "waiting",
      tone: "warn",
      priority: 80,
      label: translate("sb.status_plan"),
      detail: plans > 1 ? translate("sb.pending_more", { n: plans - 1 }) : undefined,
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
      canDismissPlans,
    };
  }

  if (swarm?.phase === "pending" && !swarmDismissed) {
    return {
      kind: "swarm_pending",
      category: "waiting",
      tone: "warn",
      priority: 78,
      label: translate("sb.status_swarm_pending"),
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  // P1：未消隐的一次性失败、蜂群中断/暂停与护栏异常停止（协调者 Failed 最高；访问会话后均消隐）
  const abnormalOutcome =
    outcomeClassified && !outcomeDismissed && outcomeClassified.category !== "cancelled"
      ? outcomeClassified
      : null;
  if (abnormalOutcome?.kind === "failed") {
    return {
      kind: abnormalOutcome.kind,
      category: abnormalOutcome.category,
      tone: abnormalOutcome.tone,
      priority: abnormalOutcome.priority,
      label: abnormalOutcome.label,
      detail: abnormalOutcome.detail,
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: true,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  if (swarm && (swarm.pulse?.interrupted ?? 0) > 0 && !swarmDismissed) {
    return {
      kind: "swarm_interrupted",
      category: "warning",
      tone: "warn",
      priority: 69,
      label: translate("sb.status_swarm_interrupted", { n: swarm.pulse?.interrupted ?? 0 }),
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  if (swarm?.paused && !swarmDismissed) {
    return {
      kind: "swarm_paused",
      category: "warning",
      tone: "warn",
      priority: 67,
      label: translate("sb.status_swarm_paused"),
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  if (abnormalOutcome) {
    return {
      kind: abnormalOutcome.kind,
      category: abnormalOutcome.category,
      tone: abnormalOutcome.tone,
      priority: abnormalOutcome.priority,
      label: abnormalOutcome.label,
      detail: abnormalOutcome.detail,
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: false,
      isAbnormal: true,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  // P2：进行中（细分为自动重试 / 压缩上下文 / 常规 Working）
  if (isRunning) {
    const isRetrying = summary?.activity_kind === "retrying";
    if (isRetrying) {
      const hasCount =
        typeof summary?.retry_attempt === "number" &&
        typeof summary?.retry_max_attempts === "number" &&
        summary.retry_max_attempts > 0;
      return {
        kind: "retrying",
        category: "running",
        tone: "warn",
        priority: 55,
        label: hasCount
          ? translate("sb.status_retrying_n", {
              attempt: summary.retry_attempt ?? 1,
              max: summary.retry_max_attempts ?? 1,
            })
          : translate("sb.status_retrying"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    if (summary?.activity_kind === "rate_limited") {
      return {
        kind: "rate_limited",
        category: "running",
        tone: "warn",
        priority: 55,
        label: translate("sb.status_rate_limited"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    if (summary?.activity_kind === "queued") {
      return {
        kind: "queued",
        category: "running",
        tone: "warn",
        priority: 54,
        label: translate("sb.status_queued"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    // 已订阅的运行会话以实时阶段为准，避免较迟更新的全局摘要把标题改回压缩中。
    const isCompacting =
      localRunning && local?.compacting !== undefined
        ? local.compacting
        : summary?.activity_kind === "compacting" || summary?.active_operation_kind === "compact";
    if (isCompacting) {
      return {
        kind: "compacting",
        category: "running",
        tone: "neutral",
        priority: 52,
        label: translate("sb.status_compacting"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    if (swarm?.phase === "planning") {
      return {
        kind: "swarm_planning",
        category: "running",
        tone: "brand",
        priority: 51,
        label: translate("sb.status_swarm_planning"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    if (swarm?.phase === "running" && (swarm.pulse?.working ?? 0) > 0) {
      const members = swarm.pulse?.members ?? 0;
      const working = swarm.pulse?.working ?? 0;
      return {
        kind: "swarm_working",
        category: "running",
        tone: "brand",
        priority: 50,
        label:
          members > 0
            ? translate("sb.status_swarm_working_both", { working, members })
            : translate("sb.running"),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    if (swarm?.phase === "running" && (swarm.pulse?.queued ?? 0) > 0) {
      return {
        kind: "swarm_queued",
        category: "running",
        tone: "brand",
        priority: 49,
        label: translate("sb.status_swarm_queued", { n: swarm.pulse?.queued ?? 0 }),
        dismissible: activeDismissible,
        hasUndismissedAlert,
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread || hasUndismissedAlert,
      };
    }
    return {
      kind: "working",
      category: "running",
      tone: "neutral",
      priority: 50,
      label: translate("sb.running"),
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: true,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread || hasUndismissedAlert,
    };
  }

  // P2.5：协调者空闲但蜂群仍在后台运行 / 排队 / 规划
  if (swarm?.phase === "planning") {
    return {
      kind: "swarm_planning",
      category: "running",
      tone: "brand",
      priority: 51,
      label: translate("sb.status_swarm_planning"),
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: true,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread || hasUndismissedAlert,
    };
  }
  if (swarm?.phase === "running" && (swarm.pulse?.working ?? 0) > 0) {
    return {
      kind: "swarm_working",
      category: "running",
      tone: "brand",
      priority: 50,
      label: swarmWorkingLabel(swarm, translate),
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: true,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread || hasUndismissedAlert,
    };
  }
  if (swarm?.phase === "running" && (swarm.pulse?.queued ?? 0) > 0) {
    return {
      kind: "swarm_queued",
      category: "running",
      tone: "brand",
      priority: 49,
      label: translate("sb.status_swarm_queued", { n: swarm.pulse?.queued ?? 0 }),
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: todo,
      isBlocking: false,
      isRunning: true,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread || hasUndismissedAlert,
    };
  }

  // P3：用户手动标记的蓝色 Todo 状态（点击进入会话不自动清除，须点「标为已完成」）
  if (todo) {
    return {
      kind: "todo",
      category: "todo",
      tone: "brand",
      priority: 40,
      label: translate("sb.status_todo"),
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: true,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  // P4：已手动取消（一次性提示，访问会话或标为完成后恢复普通会话）
  if (outcomeClassified?.category === "cancelled" && !outcomeDismissed) {
    return {
      kind: "cancelled",
      category: "cancelled",
      tone: "muted",
      priority: outcomeClassified.priority,
      label: outcomeClassified.label,
      detail: outcomeClassified.detail,
      outcomeKey,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: false,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  // 跨进程写锁占用（如同时在 TUI 打开运行）
  if (session.lock) {
    const frontend = session.lock.frontend || "";
    const detail = session.lock.process_name
      ? `${session.lock.process_name} (PID ${session.lock.pid})`
      : `PID ${session.lock.pid}`;
    return {
      kind: "locked",
      category: "locked",
      tone: "muted",
      priority: 25,
      label: frontend
        ? translate("sb.status_locked", { frontend })
        : translate("sb.status_locked_generic"),
      detail,
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: false,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: unread || hasUndismissedAlert,
    };
  }

  // 后台刚完成未读
  if (unread) {
    return {
      kind: "unread",
      category: "unread",
      tone: "brand",
      priority: 20,
      label: relativeTime(session.updated_at_ms),
      dismissible: activeDismissible,
      hasUndismissedAlert,
      isTodo: false,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: true,
      canMarkDone: true,
    };
  }

  // 默认空闲（包含所有工蜂与协调者均已停下的蜂群会话）
  return {
    kind: "idle",
    category: "idle",
    tone: "neutral",
    priority: 0,
    label: relativeTime(session.updated_at_ms),
    dismissible: activeDismissible,
    hasUndismissedAlert,
    isTodo: false,
    isBlocking: false,
    isRunning: false,
    isAbnormal: false,
    isUnread: false,
    canMarkDone: false,
  };
}

export type StatusBucketSummary = {
  waiting: number;
  failed: number;
  warning: number;
  running: number;
  todo: number;
  unread: number;
  /** 组内或全局最具代表性的状态类别（用于单个指示点/角标配色）。 */
  lead: "waiting" | "error" | "warning" | "running" | "todo" | "unread" | null;
  /** 对应 `lead` 的条目数。 */
  leadCount: number;
  /** 悬停 Tooltip 用的一行汇总文案。 */
  tooltip: string;
};

export function summarizeStatuses(
  statuses: readonly ResolvedSessionStatus[],
  translate: typeof defaultTranslate = defaultTranslate,
): StatusBucketSummary {
  let waiting = 0;
  let failed = 0;
  let warning = 0;
  let running = 0;
  let todo = 0;
  let unread = 0;

  for (const status of statuses) {
    if (status.category === "waiting") waiting += 1;
    else if (status.category === "error") failed += 1;
    else if (status.category === "warning") warning += 1;
    else if (status.category === "running") running += 1;
    else if (status.category === "todo") todo += 1;
    else if (status.category === "unread") unread += 1;
  }

  let lead: StatusBucketSummary["lead"] = null;
  let leadCount = 0;
  if (waiting > 0) {
    lead = "waiting";
    leadCount = waiting;
  } else if (failed > 0) {
    lead = "error";
    leadCount = failed;
  } else if (warning > 0) {
    lead = "warning";
    leadCount = warning;
  } else if (running > 0) {
    lead = "running";
    leadCount = running;
  } else if (todo > 0) {
    lead = "todo";
    leadCount = todo;
  } else if (unread > 0) {
    lead = "unread";
    leadCount = unread;
  }

  const parts: string[] = [];
  if (waiting > 0) parts.push(translate("sb.summary_waiting", { n: waiting }));
  if (failed > 0) parts.push(translate("sb.summary_failed", { n: failed }));
  if (warning > 0) parts.push(translate("sb.summary_warning", { n: warning }));
  if (running > 0) parts.push(translate("sb.summary_running", { n: running }));
  if (todo > 0) parts.push(translate("sb.summary_todo", { n: todo }));
  if (unread > 0) parts.push(translate("sb.summary_unread", { n: unread }));

  return {
    waiting,
    failed,
    warning,
    running,
    todo,
    unread,
    lead,
    leadCount,
    tooltip: parts.join(" · "),
  };
}
