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
  type SessionWaitingKind,
} from "@/protocol/types";

export type SessionDisplayKind =
  | "waiting_permission"
  | "waiting_workflow_approval"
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
  | "compacting"
  | "working"
  | "workflow_running"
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
  /** 当前终态指纹；供「标为已完成 / 标为 Todo」精确消隐旧异常，新失败自动重新显现。 */
  outcomeKey?: string;
  /** 用户是否手动标记了蓝色 Todo。 */
  isTodo: boolean;
  /** 是否正阻塞等待人工处理。 */
  isBlocking: boolean;
  /** 是否处于运行/重试/压缩/工作流进行中。 */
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
  pendingWorkflowApprovals?: number;
  pendingPlans?: number;
  browserWaiting?: boolean;
  workflowRunning?: number;
};

export type ResolveSessionStatusInput = {
  session: SessionInfo;
  summary?: SessionStatusSummary | null;
  active?: boolean;
  local?: ActiveSessionSignals;
  unread?: boolean;
  todo?: boolean;
  dismissedOutcome?: string;
  translate?: typeof defaultTranslate;
};

/** 为终态异常/工作流报错生成稳定指纹；同一次错误被「标为已完成」后不再重复打扰。 */
export function outcomeKeyOf(summary?: SessionStatusSummary | null): string | undefined {
  if (!summary) return undefined;
  const outcome = summary.last_outcome;
  if (outcome) {
    const reason = outcome.finish_reason ? finishReasonKey(outcome.finish_reason) : "";
    const stamp =
      outcome.operation_id || String(outcome.finished_at_ms ?? summary.updated_at_ms ?? 0);
    return `outcome:${outcome.phase}:${reason}:${stamp}`;
  }
  if (summary.workflow_errored) {
    return `workflow_error:${summary.updated_at_ms ?? summary.version}`;
  }
  return undefined;
}

function resolveWaitingKind(
  summary: SessionStatusSummary | null | undefined,
  session: SessionInfo,
  active: boolean,
  local?: ActiveSessionSignals,
): { kind: SessionWaitingKind | null; totalPending: number } {
  const localPerms = active ? (local?.pendingPermissions ?? 0) : 0;
  const localWfApprovals = active ? (local?.pendingWorkflowApprovals ?? 0) : 0;
  const localAsks = active ? (local?.pendingAsks ?? 0) : 0;
  const localBrowser = active ? Boolean(local?.browserWaiting) : false;
  const plans =
    active && local?.pendingPlans !== undefined
      ? local.pendingPlans
      : (summary?.pending_plans ?? session.pending_plans ?? 0);

  const summaryInteractions = summary?.pending_interactions ?? 0;
  const summaryBrowser = Boolean(summary?.browser_waiting);
  const localInteractionCount = localPerms + localWfApprovals + localAsks;
  const totalPending =
    Math.max(localInteractionCount, summaryInteractions) +
    (localBrowser || summaryBrowser ? 1 : 0) +
    plans;

  if (localPerms > 0) return { kind: "permission", totalPending };
  if (localWfApprovals > 0) return { kind: "workflow_approval", totalPending };
  if (localBrowser || summaryBrowser) {
    if (summary?.waiting_kind === "permission") return { kind: "permission", totalPending };
    if (summary?.waiting_kind === "workflow_approval") {
      return { kind: "workflow_approval", totalPending };
    }
    return { kind: "browser", totalPending };
  }
  if (localAsks > 0) {
    if (summary?.waiting_kind === "permission") return { kind: "permission", totalPending };
    if (summary?.waiting_kind === "workflow_approval") {
      return { kind: "workflow_approval", totalPending };
    }
    return { kind: "ask", totalPending };
  }

  if (summary?.waiting_kind) {
    // 活跃视图下本地已解决 plan 且无其他待处理项时，不因滞后的 summary 残留 plan 状态。
    if (summary.waiting_kind === "plan" && plans <= 0 && summaryInteractions <= 0) {
      return { kind: null, totalPending: 0 };
    }
    return { kind: summary.waiting_kind, totalPending };
  }
  if (summary?.state === "waiting_interaction") {
    return { kind: "ask", totalPending: Math.max(totalPending, 1) };
  }
  if (plans > 0) return { kind: "plan", totalPending };
  return { kind: null, totalPending: 0 };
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

export function resolveSessionStatus(input: ResolveSessionStatusInput): ResolvedSessionStatus {
  const {
    session,
    summary,
    active = false,
    local,
    unread = false,
    todo = false,
    dismissedOutcome,
    translate = defaultTranslate,
  } = input;

  const isRunning =
    (active && Boolean(local?.running)) ||
    summary?.state === "running" ||
    (summary?.workflow_running ?? 0) > 0 ||
    (active && (local?.workflowRunning ?? 0) > 0);

  const outcomeKey = isRunning ? undefined : outcomeKeyOf(summary);
  const outcomeDismissed = Boolean(outcomeKey && dismissedOutcome === outcomeKey);

  // P0：阻塞等待人工处理（优先级永远高于运行中，绝不被 Working 吞掉）
  const { kind: waitingKind, totalPending } = resolveWaitingKind(summary, session, active, local);
  if (waitingKind) {
    const extraDetail =
      totalPending > 1 ? translate("sb.pending_more", { n: totalPending - 1 }) : undefined;
    const map: Record<
      SessionWaitingKind,
      { kind: SessionDisplayKind; priority: number; label: string }
    > = {
      permission: {
        kind: "waiting_permission",
        priority: 100,
        label: translate("sb.status_permission"),
      },
      workflow_approval: {
        kind: "waiting_workflow_approval",
        priority: 95,
        label: translate("sb.status_workflow_approval"),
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
      plan: {
        kind: "waiting_plan",
        priority: 80,
        label: translate("sb.status_plan"),
      },
    };
    const matched = map[waitingKind];
    const canDismissPlans = waitingKind === "plan" && !isRunning;
    return {
      kind: matched.kind,
      category: "waiting",
      tone: "warn",
      priority: matched.priority,
      label: matched.label,
      detail: extraDetail,
      outcomeKey,
      isTodo: todo,
      isBlocking: true,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: canDismissPlans || todo || unread,
      canDismissPlans,
    };
  }

  // P1：未消隐的失败与护栏异常停止（仅非运行态；新一轮操作开始即自动解除）
  if (!isRunning && !outcomeDismissed) {
    if (summary?.last_outcome) {
      const classified = classifyOutcome(summary.last_outcome, translate);
      if (classified && classified.category !== "cancelled") {
        return {
          kind: classified.kind,
          category: classified.category,
          tone: classified.tone,
          priority: classified.priority,
          label: classified.label,
          detail: classified.detail,
          outcomeKey,
          isTodo: todo,
          isBlocking: false,
          isRunning: false,
          isAbnormal: true,
          isUnread: unread,
          canMarkDone: true,
        };
      }
    }
    if (summary?.workflow_errored) {
      return {
        kind: "failed",
        category: "error",
        tone: "destructive",
        priority: 70,
        label: translate("sb.status_workflow_failed"),
        outcomeKey,
        isTodo: todo,
        isBlocking: false,
        isRunning: false,
        isAbnormal: true,
        isUnread: unread,
        canMarkDone: true,
      };
    }
  }

  // P2：进行中（细分为自动重试 / 压缩上下文 / 后台工作流 / 常规 Working）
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
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread,
      };
    }
    const isCompacting =
      summary?.activity_kind === "compacting" ||
      summary?.active_operation_kind === "compact" ||
      (active && Boolean(local?.compacting));
    if (isCompacting) {
      return {
        kind: "compacting",
        category: "running",
        tone: "neutral",
        priority: 52,
        label: translate("sb.status_compacting"),
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread,
      };
    }
    const isWorkflowOnly =
      summary?.activity_kind === "workflow" ||
      (!summary?.active_operation_id &&
        !(active && local?.running) &&
        ((summary?.workflow_running ?? 0) > 0 || (active && (local?.workflowRunning ?? 0) > 0)));
    if (isWorkflowOnly) {
      return {
        kind: "workflow_running",
        category: "running",
        tone: "neutral",
        priority: 48,
        label: translate("sb.status_workflow_running"),
        isTodo: todo,
        isBlocking: false,
        isRunning: true,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: todo || unread,
      };
    }
    return {
      kind: "working",
      category: "running",
      tone: "neutral",
      priority: 50,
      label: translate("sb.running"),
      isTodo: todo,
      isBlocking: false,
      isRunning: true,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: todo || unread,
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
      isTodo: true,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: true,
    };
  }

  // P4：已手动取消（未手动标为完成前给予轻量灰提示）
  if (!outcomeDismissed && summary?.last_outcome) {
    const classified = classifyOutcome(summary.last_outcome, translate);
    if (classified && classified.category === "cancelled") {
      return {
        kind: "cancelled",
        category: "cancelled",
        tone: "muted",
        priority: classified.priority,
        label: classified.label,
        detail: classified.detail,
        outcomeKey,
        isTodo: false,
        isBlocking: false,
        isRunning: false,
        isAbnormal: false,
        isUnread: unread,
        canMarkDone: true,
      };
    }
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
      isTodo: false,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: unread,
      canMarkDone: unread,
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
      isTodo: false,
      isBlocking: false,
      isRunning: false,
      isAbnormal: false,
      isUnread: true,
      canMarkDone: true,
    };
  }

  // 默认空闲
  return {
    kind: "idle",
    category: "idle",
    tone: "neutral",
    priority: 0,
    label: relativeTime(session.updated_at_ms),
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
  running: number;
  todo: number;
  unread: number;
  /** 组内或全局最具代表性的状态类别（用于单个指示点/角标配色）。 */
  lead: "waiting" | "error" | "running" | "todo" | "unread" | null;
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
  let running = 0;
  let todo = 0;
  let unread = 0;

  for (const status of statuses) {
    if (status.category === "waiting") waiting += 1;
    else if (status.category === "error" || status.category === "warning") failed += 1;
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
  if (running > 0) parts.push(translate("sb.summary_running", { n: running }));
  if (todo > 0) parts.push(translate("sb.summary_todo", { n: todo }));
  if (unread > 0) parts.push(translate("sb.summary_unread", { n: unread }));

  return {
    waiting,
    failed,
    running,
    todo,
    unread,
    lead,
    leadCount,
    tooltip: parts.join(" · "),
  };
}
