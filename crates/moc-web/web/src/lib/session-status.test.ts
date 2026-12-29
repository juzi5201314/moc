import { beforeEach, describe, expect, it } from "vitest";
import { t, useI18n } from "@/lib/i18n";
import { outcomeKeyOf, resolveSessionStatus, summarizeStatuses } from "@/lib/session-status";
import type { SessionInfo, SessionStatusSummary } from "@/protocol/types";
import type { DismissedSessionAlerts } from "@/store/session-meta";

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
    dismissedAlerts?: DismissedSessionAlerts;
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
    dismissedAlerts: opts?.dismissedAlerts,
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
      isBlocking: true,
      canMarkDone: false,
    });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "browser",
        browser_waiting: true,
      }),
    ).toMatchObject({
      kind: "waiting_browser",
      label: "Browser needs you",
      category: "waiting",
      isBlocking: true,
    });

    expect(
      resolve({
        state: "waiting_interaction",
        waiting_kind: "ask",
        pending_interactions: 1,
      }),
    ).toMatchObject({
      kind: "waiting_ask",
      label: "Waiting for answer",
      category: "waiting",
      isBlocking: true,
    });

    // 待审计划属于一次性提醒（非实时阻塞），已读后消隐回普通空闲态
    const waitingPlan = resolve({
      state: "waiting_interaction",
      waiting_kind: "plan",
      pending_plans: 1,
    });
    expect(waitingPlan).toMatchObject({
      kind: "waiting_plan",
      label: "Plan ready",
      category: "waiting",
      isBlocking: false,
      canMarkDone: true,
      canDismissPlans: true,
    });
    expect(
      resolve(
        { state: "waiting_interaction", waiting_kind: "plan", pending_plans: 1 },
        { dismissedAlerts: waitingPlan.dismissible },
      ),
    ).toMatchObject({ kind: "idle", category: "idle" });
    expect(resolve({ state: "running", waiting_kind: "plan", pending_plans: 1 })).toMatchObject({
      kind: "waiting_plan",
      isBlocking: false,
      canMarkDone: true,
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
    const failedResolved = resolve(failedSummary, { todo: true });
    const key = outcomeKeyOf(failedSummary);
    expect(resolve(failedSummary, { todo: true, dismissedAlerts: { outcome: key } })).toMatchObject(
      {
        kind: "todo",
        category: "todo",
        label: "Todo",
      },
    );

    // 重启后冷扫描回放同类失败（无 operation_id、时间戳未超过已读时刻）不复现，
    // 即使后续标题/模型变更推进了 session.updated_at_ms 也不应误判为新失败；新终态时间戳才重新显现。
    expect(
      resolve(
        {
          state: "idle",
          updated_at_ms: 9999,
          last_outcome: {
            phase: "failed",
            finish_reason: { Other: "error" },
            finished_at_ms: 120,
          },
        },
        {
          session: { updated_at_ms: 9999 },
          dismissedAlerts: failedResolved.dismissible,
        },
      ),
    ).toMatchObject({ kind: "idle", category: "idle" });
    expect(
      resolve(
        {
          state: "idle",
          last_outcome: {
            phase: "failed",
            finish_reason: { Other: "error" },
            finished_at_ms: 500,
          },
        },
        { dismissedAlerts: failedResolved.dismissible },
      ),
    ).toMatchObject({ kind: "failed", category: "error" });

    // 已取消同样属于一次性提示，已读后恢复普通空闲态
    const cancelled = resolve({
      state: "idle",
      last_outcome: { operation_id: "op-cancel", phase: "cancelled", finish_reason: "Cancelled" },
    });
    expect(cancelled).toMatchObject({
      kind: "cancelled",
      category: "cancelled",
      canMarkDone: true,
    });
    expect(
      resolve(
        {
          state: "idle",
          last_outcome: {
            operation_id: "op-cancel",
            phase: "cancelled",
            finish_reason: "Cancelled",
          },
        },
        { dismissedAlerts: cancelled.dismissible },
      ),
    ).toMatchObject({ kind: "idle", category: "idle" });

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

    // 蜂群全员停下且无暂停/中断时：协调者空闲回退为普通空闲态，协调者运行显示普通 Working
    const resting = resolve({
      state: "idle",
      swarm: {
        phase: "running",
        pulse: { members: 5, working: 0, queued: 0, interrupted: 0 },
      },
    });
    expect(resting).toMatchObject({
      kind: "idle",
      category: "idle",
      isRunning: false,
    });
    expect(summarizeStatuses([resting], t)).toMatchObject({ running: 0, lead: null });
    expect(
      resolve({
        state: "running",
        swarm: {
          phase: "running",
          pulse: { members: 5, working: 0, queued: 0, interrupted: 0 },
        },
      }),
    ).toMatchObject({ kind: "working", category: "running", label: "Working" });

    // 蜂群暂停 / 中断 / 草案待审均为一次性提醒：未读时提醒，已读消隐后恢复普通会话（保留 Todo）
    const pausedSummary: Partial<SessionStatusSummary> = {
      state: "idle",
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 2, working: 0, queued: 0, interrupted: 0 },
      },
    };
    const paused = resolve(pausedSummary);
    expect(paused).toMatchObject({
      kind: "swarm_paused",
      category: "warning",
      tone: "warn",
      canMarkDone: true,
    });
    expect(summarizeStatuses([paused], t)).toMatchObject({
      failed: 0,
      warning: 1,
      lead: "warning",
      leadCount: 1,
      tooltip: "1 warnings",
    });
    expect(resolve(pausedSummary, { dismissedAlerts: paused.dismissible })).toMatchObject({
      kind: "idle",
      category: "idle",
    });
    expect(
      resolve(pausedSummary, { todo: true, dismissedAlerts: paused.dismissible }),
    ).toMatchObject({
      kind: "todo",
      category: "todo",
    });

    // 叠加多个一次性提醒（待审计划 + 蜂群中断暂停 + 挂起）时 dismissible 收集全部维度，一次消隐干净
    const stackedSummary: Partial<SessionStatusSummary> = {
      state: "idle",
      pending_plans: 1,
      waiting_kind: "plan",
      swarm: {
        phase: "running",
        paused: true,
        pulse: { members: 4, working: 0, queued: 0, interrupted: 1 },
      },
      last_outcome: {
        operation_id: "op-suspend",
        phase: "failed",
        finish_reason: { Other: "suspended" },
      },
    };
    const stacked = resolve(stackedSummary);
    expect(stacked.kind).toBe("waiting_plan");
    expect(stacked.dismissible).toMatchObject({
      plan: "plan:1",
      swarm: "swarm:interrupted:1",
      outcomeKind: "suspended",
    });
    expect(resolve(stackedSummary, { dismissedAlerts: stacked.dismissible })).toMatchObject({
      kind: "idle",
      category: "idle",
    });

    // 运行期已读 1 名中断工蜂（paused=false），重启后转为 paused=true 不得因指纹漂移复现
    const liveInterrupted = resolve({
      state: "idle",
      swarm: {
        phase: "running",
        paused: false,
        pulse: { members: 4, working: 0, queued: 0, interrupted: 1 },
      },
    });
    expect(liveInterrupted.dismissible?.swarm).toBe("swarm:interrupted:1");
    expect(
      resolve(
        {
          state: "idle",
          swarm: {
            phase: "running",
            paused: true,
            pulse: { members: 4, working: 0, queued: 0, interrupted: 1 },
          },
        },
        { dismissedAlerts: liveInterrupted.dismissible },
      ),
    ).toMatchObject({ kind: "idle", category: "idle" });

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
