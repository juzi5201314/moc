// 子代理排序、状态样式与耗时计算，供 Overview Panel、Full View 与侧面板共用。

import type { MsgKey } from "@/lib/i18n";
import type { AgentInfo, AgentStatus, SuspendReasonKind } from "@/protocol/types";

export const AGENT_STATUS_STYLE: Record<AgentStatus, { label: MsgKey; dot: string; tone: string }> =
  {
    queued: { label: "ag.queued", dot: "bg-warn", tone: "text-warn" },
    running: { label: "ag.running", dot: "bg-brand animate-pulse", tone: "text-brand" },
    suspended: { label: "ag.suspended", dot: "bg-warn", tone: "text-warn" },
    idle: { label: "ag.idle", dot: "bg-text-tertiary", tone: "text-text-tertiary" },
    completed: { label: "ag.completed", dot: "bg-success", tone: "text-success" },
    stopped: { label: "ag.stopped", dot: "bg-text-tertiary", tone: "text-text-tertiary" },
    failed: { label: "ag.failed", dot: "bg-destructive", tone: "text-destructive" },
    archived: { label: "ag.archived", dot: "bg-text-tertiary", tone: "text-text-tertiary" },
  };

const STATUS_RANK: Record<AgentStatus, number> = {
  running: 0,
  queued: 1,
  suspended: 2,
  failed: 3,
  completed: 4,
  idle: 5,
  stopped: 6,
  archived: 7,
};

export function isSubagentActive(status?: AgentStatus, running?: boolean): boolean {
  return Boolean(running) || status === "running" || status === "queued";
}

/** 处于上游限流/故障自动恢复监督中（用户仍可手动立即重试或停止）。 */
export function isSubagentAutoRecovering(
  agent?: Pick<AgentInfo, "status" | "auto_recovering"> | null,
): boolean {
  return agent?.status === "suspended" && Boolean(agent.auto_recovering);
}

/** 受管角色只能观察，不能单独停止或重试。 */
export function isManagedSubagent(agent?: Pick<AgentInfo, "preset"> | null): boolean {
  return (
    agent?.preset === "plan-reviewer" ||
    agent?.preset === "boost-worker" ||
    agent?.preset === "boost-improver" ||
    agent?.preset === "turbo-helper" ||
    Boolean(agent?.preset?.startsWith("swarm-"))
  );
}

/** 可手动发起 `agent/retry` 的状态：上游挂起、失败或已停止。 */
export function isSubagentRetryable(status?: AgentStatus, running?: boolean): boolean {
  if (isSubagentActive(status, running)) return false;
  return status === "suspended" || status === "failed" || status === "stopped";
}

/** 可手动发起 `agent/stop` 的状态：运行/排队中或上游挂起等待恢复中。 */
export function isSubagentStoppable(status?: AgentStatus, running?: boolean): boolean {
  return isSubagentActive(status, running) || status === "suspended";
}

/** 状态点样式：自动恢复中追加脉冲动效提示后台探测仍在进行。 */
export function subagentStatusDot(agent: Pick<AgentInfo, "status" | "auto_recovering">): string {
  if (isSubagentAutoRecovering(agent)) return "bg-warn animate-pulse";
  return AGENT_STATUS_STYLE[agent.status].dot;
}

/** 带限流自动恢复倒计时与细分挂起原因的状态标签。 */
export function formatAgentStatusLabel(
  info: {
    status: AgentStatus;
    suspend_reason?: SuspendReasonKind | null;
    auto_recovering?: boolean;
    retry_at_ms?: number | null;
  },
  translate: (key: MsgKey, params?: Record<string, string | number>) => string,
  nowMs = Date.now(),
): string {
  if (info.status === "suspended") {
    if (info.auto_recovering) {
      if (info.retry_at_ms && info.retry_at_ms > nowMs) {
        const secs = Math.ceil((info.retry_at_ms - nowMs) / 1000);
        return `${translate("ag.throttled")} ${secs}s`;
      }
      return translate("ag.throttled");
    }
    switch (info.suspend_reason) {
      case "user_paused":
      case "process_hibernate":
        return translate("ag.paused");
      case "crash_interrupted":
        return translate("ag.interrupted");
      case "escalated":
        return translate("ag.escalated");
      default:
        return translate("ag.suspended");
    }
  }
  return translate(AGENT_STATUS_STYLE[info.status].label);
}

/** 按运行态优先，归档项排在最后，同态按更新时间倒序。 */
export function sortSubagents(agents: Iterable<AgentInfo>): AgentInfo[] {
  return [...agents].sort(
    (left, right) =>
      STATUS_RANK[left.status] - STATUS_RANK[right.status] ||
      right.updated_at_ms - left.updated_at_ms ||
      right.created_at_ms - left.created_at_ms ||
      left.id.localeCompare(right.id),
  );
}

/** 子代理耗时（毫秒）：运行中或自动恢复中相对当前时刻动态增长，结束后固定为更新与创建之差。 */
export function subagentDurationMs(agent: AgentInfo, nowMs: number): number | null {
  if (!agent.created_at_ms || agent.created_at_ms <= 0) return null;
  if (isSubagentActive(agent.status) || isSubagentAutoRecovering(agent)) {
    return Math.max(0, nowMs - agent.created_at_ms);
  }
  if (agent.updated_at_ms >= agent.created_at_ms) {
    return agent.updated_at_ms - agent.created_at_ms;
  }
  return null;
}
