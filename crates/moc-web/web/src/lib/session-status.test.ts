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
        activity_kind: "rate_limited",
      }),
    ).toMatchObject({
      kind: "rate_limited",
      category: "running",
      tone: "warn",
      label: "Rate-limited",
    });

    expect(
      resolve({
        state: "running",
        activity_kind: "queued",
      }),
    ).toMatchObject({ kind: "queued", category: "running", tone: "warn", label: "Queued" });

    expect(
      resolve({
        state: "running",
        activity_kind: "compacting",
      }),
    ).toMatchObject({ kind: "compacting", category: "running", label: "Compacting" });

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

  it("协调者空闲时仍可展示蜂群运行、中断、暂停与待审状态", () => {
    expect(
      resolve({
        state: "idle",
        swarm: {
          phase: "running",
          pulse: { members: 15, working: 6, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({
      kind: "swarm_working",
      category: "running",
      tone: "brand",
      isRunning: true,
      label: "Swarm · 6/15 working",
    });

    expect(
      resolve({
        state: "running",
        swarm: {
          phase: "running",
          pulse: { members: 5, working: 2, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({
      kind: "swarm_working",
      category: "running",
      tone: "brand",
      isRunning: true,
      label: "Working · 2/5 swarm",
    });

    expect(
      resolve({
        state: "idle",
        swarm: {
          phase: "running",
          paused: true,
          pulse: { members: 5, working: 0, queued: 0, interrupted: 1 },
        },
      }),
    ).toMatchObject({
      kind: "swarm_interrupted",
      category: "warning",
      tone: "warn",
      label: "Swarm · 1 interrupted",
    });

    expect(
      resolve({
        state: "idle",
        swarm: {
          phase: "pending",
          pulse: { members: 4, working: 0, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({
      kind: "swarm_pending",
      category: "waiting",
      tone: "warn",
      isBlocking: false,
      label: "Swarm · pending",
    });

    // 开启但暂时无成员在途时仍显示静态蜂群状态，但不计入 running 汇总
    const resting = resolve({
      state: "idle",
      swarm: {
        phase: "running",
        pulse: { members: 5, working: 0, queued: 0, interrupted: 0 },
      },
    });
    expect(resting).toMatchObject({
      kind: "swarm_idle",
      category: "idle",
      tone: "brand",
      isRunning: false,
      label: "Swarm · waiting",
    });
    expect(summarizeStatuses([resting], t)).toMatchObject({ running: 0, lead: null });

    // swarm_paused（warning）计入 warning 而非 failed，不与真实失败混淆。
    const paused = resolve({
      state: "idle",
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 2, working: 0, queued: 0, interrupted: 0 },
      },
    });
    expect(paused).toMatchObject({ kind: "swarm_paused", category: "warning", tone: "warn" });
    expect(summarizeStatuses([paused], t)).toMatchObject({
      failed: 0,
      warning: 1,
      lead: "warning",
      leadCount: 1,
      tooltip: "1 warnings",
    });

    // 已完成且无活动成员时回退为空闲
    expect(
      resolve({
        state: "idle",
        swarm: {
          phase: "complete",
          pulse: { members: 5, working: 0, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({ kind: "idle", category: "idle" });

    // 协调者阻塞等待始终优先于蜂群运行
    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "permission",
        pending_interactions: 1,
        swarm: {
          phase: "running",
          pulse: { members: 5, working: 2, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({ kind: "waiting_permission", category: "waiting" });
  });
});
