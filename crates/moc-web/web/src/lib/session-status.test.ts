import { beforeEach, describe, expect, it } from "vitest";
import { t, useI18n } from "@/lib/i18n";
import { outcomeKeyOf, resolveSessionStatus, summarizeStatuses } from "@/lib/session-status";
import type { SessionInfo, SessionStatusSummary } from "@/protocol/types";

const baseSession: SessionInfo = {
  id: "s-1",
  title: "Demo",
  cwd: "/repo/demo",
  model: "p/m",
  engine: "standard",
  autonomy: "default",
  permission: "workspace",
  plan_active: false,
  fast_mode: false,
  engine_locked: false,
  created_at_ms: 100,
  updated_at_ms: 100,
};

beforeEach(() => {
  useI18n.setState({ locale: "en" });
});

function resolve(
  summary: Partial<SessionStatusSummary> | undefined,
  opts?: {
    session?: Partial<SessionInfo>;
    todo?: boolean;
    unread?: boolean;
    dismissedOutcome?: string;
  },
) {
  const fullSummary: SessionStatusSummary | undefined = summary
    ? { session_id: "s-1", version: 1, state: "idle", ...summary }
    : undefined;
  return resolveSessionStatus({
    session: { ...baseSession, ...opts?.session },
    summary: fullSummary,
    active: false,
    todo: opts?.todo,
    unread: opts?.unread,
    dismissedOutcome: opts?.dismissedOutcome,
    translate: t,
  });
}

describe("resolveSessionStatus", () => {
  it("区分所有阻塞等待子类且按 P0 优先级排序", () => {
    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "permission",
        pending_interactions: 1,
        browser_waiting: true,
      }),
    ).toMatchObject({
      kind: "waiting_permission",
      label: "Approval needed",
      category: "waiting",
      canMarkDone: false,
    });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "browser",
        browser_waiting: true,
      }),
    ).toMatchObject({ kind: "waiting_browser", label: "Browser needs you", category: "waiting" });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "workflow_approval",
        pending_interactions: 1,
      }),
    ).toMatchObject({
      kind: "waiting_workflow_approval",
      label: "Workflow approval",
      category: "waiting",
    });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "ask",
        pending_interactions: 1,
      }),
    ).toMatchObject({ kind: "waiting_ask", label: "Waiting for answer", category: "waiting" });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "plan",
        pending_plans: 1,
      }),
    ).toMatchObject({
      kind: "waiting_plan",
      label: "Plan ready",
      category: "waiting",
      canMarkDone: true,
      canDismissPlans: true,
    });
    expect(resolve({ state: "running", waiting_kind: "plan", pending_plans: 1 })).toMatchObject({
      kind: "waiting_plan",
      canMarkDone: false,
      canDismissPlans: false,
    });
  });

  it("按失败/护栏停止 > 运行子阶段 > 手动 Todo > 取消/锁/未读/空闲分级", () => {
    const failedSummary: SessionStatusSummary = {
      session_id: "s-1",
      version: 1,
      state: "idle",
      last_outcome: {
        operation_id: "op-1",
        phase: "failed",
        error: "boom",
        finished_at_ms: 123,
      },
    };
    expect(resolve(failedSummary, { todo: true })).toMatchObject({
      kind: "failed",
      category: "error",
      label: "Failed",
      detail: "boom",
    });

    // 手动确认该异常后，若存在 Todo 标记则显现蓝色 Todo
    const key = outcomeKeyOf(failedSummary);
    expect(resolve(failedSummary, { todo: true, dismissedOutcome: key })).toMatchObject({
      kind: "todo",
      category: "todo",
      label: "Todo",
    });

    // 护栏停止与重试子阶段
    expect(
      resolve({
        state: "idle",
        last_outcome: {
          operation_id: "op-2",
          phase: "completed",
          finish_reason: "LoopDetected",
          finished_at_ms: 200,
        },
      }),
    ).toMatchObject({ kind: "stopped_loop", category: "warning", label: "Stopped · loop" });

    expect(
      resolve({
        state: "idle",
        last_outcome: {
          phase: "failed",
          finish_reason: { Other: "suspended" },
        },
      }),
    ).toMatchObject({ kind: "suspended", category: "warning", label: "Suspended" });

    expect(
      resolve({
        state: "running",
        activity_kind: "retrying",
        retry_attempt: 2,
        retry_max_attempts: 5,
      }),
    ).toMatchObject({ kind: "retrying", category: "running", label: "Retrying (2/5)" });

    expect(
      resolve({
        state: "running",
        activity_kind: "compacting",
      }),
    ).toMatchObject({ kind: "compacting", category: "running", label: "Compacting" });

    expect(resolve({ state: "idle", workflow_running: 1 })).toMatchObject({
      kind: "workflow_running",
      category: "running",
      label: "Workflow running",
    });

    // 跨进程锁与聚合统计
    const locked = resolve(undefined, {
      session: { lock: { pid: 42, frontend: "tui", acquired_at_ms: 1 } },
    });
    expect(locked).toMatchObject({ kind: "locked", category: "locked", label: "Locked (tui)" });

    const summary = summarizeStatuses(
      [
        resolve({ state: "waiting_interaction", waiting_kind: "ask", pending_interactions: 1 }),
        resolve(failedSummary),
        resolve(undefined, { todo: true }),
        resolve(undefined, { unread: true }),
        locked,
      ],
      t,
    );
    expect(summary).toMatchObject({
      waiting: 1,
      failed: 1,
      todo: 1,
      unread: 1,
      lead: "waiting",
      leadCount: 1,
    });
  });
});
