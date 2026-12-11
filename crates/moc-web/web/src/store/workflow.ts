// workflow 前端状态：按会话隔离的审批队列 + 每 run 实时视图（SessionUpdate::workflow 与
// interaction_requested/interaction_resolved 统一驱动，并可由 session/attach 快照完整恢复）。

import { produce } from "immer";
import { create } from "zustand";
import { rpc } from "@/protocol/client";
import type {
  PendingInteraction,
  SessionInfo,
  SessionWorkflowApproveParams,
  SessionWorkflowArtifactParams,
  SessionWorkflowRunParams,
  SessionWorkflowRunsParams,
  SessionWorkflowRunsResult,
  SessionWorkflowSetRoleModelParams,
  WorkflowApproval,
  WorkflowArtifactResult,
  WorkflowDecision,
  WorkflowEvent,
  WorkflowPhaseState,
  WorkflowRoleState,
  WorkflowRunSnapshot,
  WorkflowRunStatus,
  WorkflowRunSummary,
} from "@/protocol/types";
import { subscribeSessionUpdate } from "./subscriptions";

/** run 面板视图：快照 + 事件累积的实时投影。 */
export type WorkflowRunView = {
  run_id: string;
  title: string;
  status: WorkflowRunStatus | null;
  plan: Record<string, unknown> | null;
  phases: WorkflowPhaseState[];
  roles: WorkflowRoleState[];
  commands: string[];
  reports: { item: unknown; artifact_id?: string }[];
  artifacts: Record<string, unknown>[];
  holes: Record<string, unknown>[];
  usage: unknown;
  result?: unknown;
  error?: string | null;
  created_at_ms?: number | null;
  finished_at_ms?: number | null;
  resumed_from?: string | null;
  script_path?: string | null;
  /** 尾部日志（最多 200 行）。 */
  log: string[];
  /** artifact_id → 选中版本（1 起；缺省最新）。 */
  artifactVersions: Record<string, number>;
};

export type SessionWorkflowState = {
  /** 待审批请求（按到达序）。 */
  approvals: WorkflowApproval[];
  /** 已打开查看的审批（关闭后再从徽标重开）。 */
  approvalOpen: boolean;
  /** run_id → 实时视图。 */
  runs: Record<string, WorkflowRunView>;
  /** run 列表（/workflows）。 */
  runList: WorkflowRunSummary[];
};

export type WorkflowState = {
  bySession: Record<string, SessionWorkflowState>;
};

export const EMPTY_SESSION_WORKFLOW: SessionWorkflowState = {
  approvals: [],
  approvalOpen: false,
  runs: {},
  runList: [],
};

const emptySessionState = (): SessionWorkflowState => ({
  approvals: [],
  approvalOpen: false,
  runs: {},
  runList: [],
});

const emptyView = (runId: string): WorkflowRunView => ({
  run_id: runId,
  title: runId,
  status: null,
  plan: null,
  phases: [],
  roles: [],
  commands: [],
  reports: [],
  artifacts: [],
  holes: [],
  usage: null,
  result: undefined,
  error: null,
  created_at_ms: null,
  finished_at_ms: null,
  resumed_from: null,
  script_path: null,
  log: [],
  artifactVersions: {},
});

const isActiveStatus = (status: WorkflowRunStatus | null | undefined): boolean =>
  status?.state === "running" || status?.state === "pending";

/** `interaction_id -> { sessionId, requestId }`，供 `interaction_resolved` 精确关闭弹窗。 */
const approvalByInteraction = new Map<string, { sessionId: string; requestId: string }>();

export const useWorkflow = create<WorkflowState>()(() => ({
  bySession: {},
}));

const set = (fn: (state: WorkflowState) => void) => useWorkflow.setState(produce(fn));

function ensureSession(state: WorkflowState, sessionId: string): SessionWorkflowState {
  state.bySession[sessionId] ??= emptySessionState();
  return state.bySession[sessionId];
}

export function selectSessionWorkflow(
  state: WorkflowState,
  sessionId: string | null | undefined,
): SessionWorkflowState {
  if (!sessionId) return EMPTY_SESSION_WORKFLOW;
  return state.bySession[sessionId] ?? EMPTY_SESSION_WORKFLOW;
}

export function setWorkflowApprovalOpen(sessionId: string, open: boolean): void {
  set((state) => {
    ensureSession(state, sessionId).approvalOpen = open;
  });
}

export function setWorkflowRunList(sessionId: string, runs: WorkflowRunSummary[]): void {
  set((state) => {
    ensureSession(state, sessionId).runList = runs;
  });
}

export function dropSessionWorkflow(sessionId: string): void {
  for (const [interactionId, meta] of approvalByInteraction) {
    if (meta.sessionId === sessionId) approvalByInteraction.delete(interactionId);
  }
  set((state) => {
    delete state.bySession[sessionId];
  });
}

function addApproval(bucket: SessionWorkflowState, approval: WorkflowApproval): void {
  if (bucket.approvals.some((item) => item.request_id === approval.request_id)) return;
  bucket.approvals.push(approval);
  bucket.approvalOpen = true;
}

function removeApproval(bucket: SessionWorkflowState, requestId: string): void {
  bucket.approvals = bucket.approvals.filter((a) => a.request_id !== requestId);
  if (bucket.approvals.length === 0) bucket.approvalOpen = false;
}

function upsertRunList(
  bucket: SessionWorkflowState,
  runId: string,
  patch: Partial<WorkflowRunSummary> & { status: WorkflowRunStatus },
): void {
  const existing = bucket.runList.find((run) => run.run_id === runId);
  if (existing) {
    existing.status = patch.status;
    if (patch.title !== undefined) existing.title = patch.title;
    if (patch.created_at_ms !== undefined) existing.created_at_ms = patch.created_at_ms;
    if (patch.finished_at_ms !== undefined) existing.finished_at_ms = patch.finished_at_ms;
    if (patch.error !== undefined) existing.error = patch.error;
    if (patch.result !== undefined) existing.result = patch.result;
    if (patch.resumed_from !== undefined) existing.resumed_from = patch.resumed_from;
  } else {
    bucket.runList.unshift({
      run_id: runId,
      title: patch.title ?? bucket.runs[runId]?.title ?? runId,
      status: patch.status,
      created_at_ms: patch.created_at_ms ?? bucket.runs[runId]?.created_at_ms ?? Date.now(),
      finished_at_ms: patch.finished_at_ms ?? null,
      error: patch.error ?? null,
      result: patch.result,
      resumed_from: patch.resumed_from ?? null,
    });
  }
}

function setRunStatus(
  bucket: SessionWorkflowState,
  runId: string,
  status: WorkflowRunStatus,
): void {
  if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
  bucket.runs[runId].status = status;
  upsertRunList(bucket, runId, { status });
}

function pushLog(view: WorkflowRunView, line: string): void {
  view.log.push(line);
  if (view.log.length > 200) view.log.splice(0, view.log.length - 200);
}

function applyRunSnapshot(
  bucket: SessionWorkflowState,
  runId: string,
  snapshot: WorkflowRunSnapshot,
  preserveNewerTerminal = false,
): void {
  const prev = bucket.runs[runId];
  const view = emptyView(runId);
  view.log = prev?.log ?? [];
  view.artifactVersions = prev?.artifactVersions ?? {};
  view.title = snapshot.title ?? runId;
  // 若本地已收到终态事件而拉回的是更早的运行中快照，保留终态避免状态倒退。
  const keepTerminal =
    preserveNewerTerminal &&
    prev?.status != null &&
    !isActiveStatus(prev.status) &&
    isActiveStatus(snapshot.status);
  view.status = keepTerminal ? prev.status : snapshot.status;
  view.plan = (snapshot.plan as Record<string, unknown>) ?? null;
  view.phases = snapshot.phases ?? [];
  view.roles = snapshot.roles ?? [];
  view.commands = snapshot.commands ?? [];
  view.reports = (snapshot.reports ?? []).map((r) => {
    const entry = r as { item?: unknown; artifact_id?: string };
    return entry.item !== undefined
      ? { item: entry.item, artifact_id: entry.artifact_id }
      : { item: r };
  });
  view.artifacts = (snapshot.artifacts ?? []) as Record<string, unknown>[];
  view.holes = (snapshot.holes ?? []) as Record<string, unknown>[];
  view.usage = snapshot.usage;
  view.result = snapshot.result;
  view.error = snapshot.error ?? null;
  view.created_at_ms = snapshot.created_at_ms ?? null;
  view.finished_at_ms = snapshot.finished_at_ms ?? null;
  view.resumed_from = snapshot.resumed_from ?? null;
  view.script_path = snapshot.script_path ?? null;
  bucket.runs[runId] = view;
  if (view.status) {
    upsertRunList(bucket, runId, {
      title: view.title,
      status: view.status,
      created_at_ms: view.created_at_ms,
      finished_at_ms: view.finished_at_ms,
      error: view.error,
      result: view.result,
      resumed_from: view.resumed_from,
    });
  }
}

export function applyWorkflowEvent(
  bucket: SessionWorkflowState,
  runId: string,
  event: WorkflowEvent,
) {
  switch (event.kind) {
    case "approval_requested":
      addApproval(bucket, event.request);
      break;
    case "approval_resolved":
      removeApproval(bucket, event.request_id);
      break;
    case "run_status":
      setRunStatus(bucket, runId, event.status);
      break;
    case "node_updated": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      const view = bucket.runs[runId];
      view.phases = event.phases;
      view.roles = event.roles;
      break;
    }
    case "log": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      pushLog(bucket.runs[runId], `[${event.level}] ${event.message}`);
      break;
    }
    case "report": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      const view = bucket.runs[runId];
      view.reports.push({ item: event.item, artifact_id: event.artifact_id ?? undefined });
      break;
    }
    case "artifact": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      const view = bucket.runs[runId];
      const raw = (event.artifact ?? {}) as Record<string, unknown>;
      const artifact: Record<string, unknown> = {
        ...raw,
        artifact_id: typeof raw.artifact_id === "string" ? raw.artifact_id : "",
      };
      const dup = view.artifacts.some(
        (existing) =>
          existing.artifact_id === artifact.artifact_id &&
          existing.member === artifact.member &&
          existing.version === artifact.version,
      );
      if (!dup) view.artifacts.push(artifact);
      break;
    }
    case "hole_opened": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      const view = bucket.runs[runId];
      if (!view.holes.some((h) => h.name === event.name)) {
        view.holes.push({ name: event.name, prompt: event.prompt, site_id: event.site_id });
      }
      break;
    }
    case "hole_filled": {
      const view = bucket.runs[runId];
      if (view) view.holes = view.holes.filter((h) => h.name !== event.name);
      break;
    }
    case "usage": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      const view = bucket.runs[runId];
      view.usage = event.usage;
      break;
    }
    case "phase_entered": {
      if (!bucket.runs[runId]) bucket.runs[runId] = emptyView(runId);
      pushLog(bucket.runs[runId], `phase → ${event.phase}`);
      break;
    }
  }
}

/** 从 `session/attach` 快照原子恢复指定会话的 workflow 列表、活跃 run 投影与待审批弹窗。 */
export function hydrateWorkflow(
  sessionId: string,
  runList: WorkflowRunSummary[],
  activeSnapshots: WorkflowRunSnapshot[],
  pendingInteractions: PendingInteraction[],
): void {
  for (const [interactionId, meta] of approvalByInteraction) {
    if (meta.sessionId === sessionId) approvalByInteraction.delete(interactionId);
  }
  const approvals: WorkflowApproval[] = [];
  for (const interaction of pendingInteractions) {
    if (interaction.payload.kind === "workflow_approval") {
      approvalByInteraction.set(interaction.interaction_id, {
        sessionId,
        requestId: interaction.payload.approval.request_id,
      });
      approvals.push(interaction.payload.approval);
    }
  }
  set((state) => {
    const prev = state.bySession[sessionId];
    const bucket = emptySessionState();
    bucket.runList = runList;
    bucket.approvals = approvals;
    bucket.approvalOpen = approvals.length > 0;
    // 保留已有历史 run 视图的日志与版本选择，再用活跃快照覆盖权威状态。
    if (prev) bucket.runs = prev.runs;
    for (const snap of activeSnapshots) {
      applyRunSnapshot(bucket, snap.run_id, snap);
    }
    state.bySession[sessionId] = bucket;
  });
}

// 统一订阅路由：workflow 事件与交互协调事件。
subscribeSessionUpdate(({ session_id: sessionId, update }) => {
  if (update.type === "workflow") {
    set((state) => {
      const bucket = ensureSession(state, sessionId);
      applyWorkflowEvent(bucket, update.run_id, update.event);
    });
    return;
  }
  if (
    update.type === "interaction_requested" &&
    update.interaction.payload.kind === "workflow_approval"
  ) {
    const approval = update.interaction.payload.approval;
    approvalByInteraction.set(update.interaction.interaction_id, {
      sessionId,
      requestId: approval.request_id,
    });
    set((state) => {
      addApproval(ensureSession(state, sessionId), approval);
    });
    return;
  }
  if (update.type === "interaction_resolved") {
    const meta = approvalByInteraction.get(update.interaction_id);
    if (!meta) return;
    approvalByInteraction.delete(update.interaction_id);
    set((state) => {
      const bucket = state.bySession[meta.sessionId];
      if (bucket) removeApproval(bucket, meta.requestId);
    });
  }
});

// —— rpc 动作 ——

/** 进入（默认）或退出 workflow 模式；状态由 `workflow_mode_changed` 推送同步到 `info.workflow_active`。 */
export async function workflowActivate(sessionId: string, active = true): Promise<SessionInfo> {
  return rpc.call<SessionInfo>("session/workflow_activate", {
    session_id: sessionId,
    ...(active ? {} : { active: false }),
  });
}

export async function workflowApprove(
  sessionId: string,
  requestId: string,
  decision: WorkflowDecision,
): Promise<void> {
  const params: SessionWorkflowApproveParams = {
    session_id: sessionId,
    request_id: requestId,
    decision,
  };
  await rpc.call("session/workflow_approve", params);
}

export async function workflowRuns(sessionId: string): Promise<WorkflowRunSummary[]> {
  const params: SessionWorkflowRunsParams = { session_id: sessionId };
  const result = await rpc.call<SessionWorkflowRunsResult>("session/workflow_runs", params);
  return result.runs ?? [];
}

export async function workflowRun(sessionId: string, runId: string): Promise<WorkflowRunSnapshot> {
  const params: SessionWorkflowRunParams = { session_id: sessionId, run_id: runId };
  return rpc.call<WorkflowRunSnapshot>("session/workflow_run", params);
}

export async function workflowStop(sessionId: string, runId: string): Promise<void> {
  await changeRunStatus("session/workflow_stop", sessionId, runId);
}

export async function workflowResume(sessionId: string, runId: string): Promise<void> {
  await changeRunStatus("session/workflow_resume", sessionId, runId);
}

async function changeRunStatus(
  method: "session/workflow_stop" | "session/workflow_resume",
  sessionId: string,
  runId: string,
): Promise<void> {
  const params: SessionWorkflowRunParams = { session_id: sessionId, run_id: runId };
  const previousStatus = selectSessionWorkflow(useWorkflow.getState(), sessionId).runs[runId]
    ?.status;
  const summary = await rpc.call<WorkflowRunSummary>(method, params);
  if (
    selectSessionWorkflow(useWorkflow.getState(), sessionId).runs[runId]?.status === previousStatus
  ) {
    set((state) => setRunStatus(ensureSession(state, sessionId), summary.run_id, summary.status));
  }
}

export async function workflowSetRoleModel(
  sessionId: string,
  runId: string,
  roleId: string,
  model: string,
): Promise<void> {
  const params: SessionWorkflowSetRoleModelParams = {
    session_id: sessionId,
    run_id: runId,
    role_id: roleId,
    model,
  };
  await rpc.call("session/workflow_set_role_model", params);
}

export async function workflowArtifact(
  params: SessionWorkflowArtifactParams,
): Promise<WorkflowArtifactResult> {
  return rpc.call<WorkflowArtifactResult>("session/workflow_artifact", params);
}

/** 加载 run 快照灌进对应会话视图（事件投影在其上叠加）。 */
export async function openWorkflowRun(sessionId: string, runId: string): Promise<void> {
  const snapshot = await workflowRun(sessionId, runId);
  set((state) => applyRunSnapshot(ensureSession(state, sessionId), runId, snapshot));
}

/** 运行面板用快照补偿错过的状态/终态元数据；保留已累积日志与版本选择，不覆盖更新的终态。 */
export async function refreshWorkflowRun(
  sessionId: string,
  runId: string,
  signal: AbortSignal,
): Promise<void> {
  const snapshot = await workflowRun(sessionId, runId);
  if (!signal.aborted) {
    set((state) => applyRunSnapshot(ensureSession(state, sessionId), runId, snapshot, true));
  }
}

/** 当前会话的 workflow 徽标数：待审批 + 活跃 run（runs 与 runList 去重合并）。 */
export function selectWorkflowBadges(
  state: WorkflowState,
  sessionId: string | null | undefined,
): { approvals: number; runs: number } {
  const bucket = selectSessionWorkflow(state, sessionId);
  const activeIds = new Set<string>();
  for (const [id, view] of Object.entries(bucket.runs)) {
    if (isActiveStatus(view.status)) activeIds.add(id);
  }
  for (const summary of bucket.runList) {
    if (isActiveStatus(summary.status)) activeIds.add(summary.run_id);
  }
  return {
    approvals: bucket.approvals.length,
    runs: activeIds.size,
  };
}
