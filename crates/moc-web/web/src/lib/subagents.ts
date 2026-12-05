// 子代理排序、状态样式与耗时计算，供 Overview Panel、Full View 与侧面板共用。

import type { MsgKey } from "@/lib/i18n";
import type { AgentInfo, AgentStatus } from "@/protocol/types";

export const AGENT_STATUS_STYLE: Record<AgentStatus, { label: MsgKey; dot: string; tone: string }> =
  {
    queued: { label: "ag.queued", dot: "bg-warn", tone: "text-warn" },
    running: { label: "ag.running", dot: "bg-brand animate-pulse", tone: "text-brand" },
    idle: { label: "ag.idle", dot: "bg-text-tertiary", tone: "text-text-tertiary" },
    completed: { label: "ag.completed", dot: "bg-success", tone: "text-success" },
    stopped: { label: "ag.stopped", dot: "bg-text-tertiary", tone: "text-text-tertiary" },
    failed: { label: "ag.failed", dot: "bg-destructive", tone: "text-destructive" },
  };

const STATUS_RANK: Record<AgentStatus, number> = {
  running: 0,
  queued: 1,
  failed: 2,
  completed: 3,
  idle: 4,
  stopped: 5,
};

export function isSubagentActive(status?: AgentStatus, running?: boolean): boolean {
  return Boolean(running) || status === "running" || status === "queued";
}

/** 按运行态优先（Running → Queued → Failed → Completed → Idle → Stopped），同态按更新时间倒序。 */
export function sortSubagents(agents: Iterable<AgentInfo>): AgentInfo[] {
  return [...agents].sort(
    (left, right) =>
      STATUS_RANK[left.status] - STATUS_RANK[right.status] ||
      right.updated_at_ms - left.updated_at_ms ||
      right.created_at_ms - left.created_at_ms ||
      left.id.localeCompare(right.id),
  );
}

/** 子代理耗时（毫秒）：运行中相对当前时刻动态增长，结束后固定为更新与创建之差。 */
export function subagentDurationMs(agent: AgentInfo, nowMs: number): number | null {
  if (!agent.created_at_ms || agent.created_at_ms <= 0) return null;
  if (isSubagentActive(agent.status)) {
    return Math.max(0, nowMs - agent.created_at_ms);
  }
  if (agent.updated_at_ms >= agent.created_at_ms) {
    return agent.updated_at_ms - agent.created_at_ms;
  }
  return null;
}
