// workflow 面板标签视图：WorkflowRunsPanel（运行列表）+ WorkflowRunTabView（单 run 实时详情）。
// 遵循 DESIGN.md 次级面板 40px 顶栏、语义徽标、Overview/Artifacts/Log 分段切换与实时状态同步。

import {
  AlertCircleIcon,
  AlertTriangleIcon,
  CircleHelpIcon,
  ClockIcon,
  FileCode2Icon,
  GitBranchIcon,
  Loader2Icon,
  PlayIcon,
  RefreshCwIcon,
  SquareIcon,
  TerminalIcon,
} from "lucide-react";
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { toast } from "sonner";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ArtifactCard, CopySnippetButton } from "@/components/workflow/workflow-artifacts";
import { WorkflowModelSelect } from "@/components/workflow/workflow-model-select";
import { formatDuration, formatTokens, relativeTime } from "@/lib/format";
import { type MsgKey, t, useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { WorkflowPlan, WorkflowPlanRole } from "@/lib/workflow-graph";
import type { WorkflowRoleState, WorkflowRunStatus } from "@/protocol/types";
import { openWorkflowRunTab } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import {
  openWorkflowRun,
  refreshWorkflowRun,
  selectSessionWorkflow,
  setWorkflowApprovalOpen,
  setWorkflowRunList,
  useWorkflow,
  workflowResume,
  workflowRuns,
  workflowSetRoleModel,
  workflowStop,
} from "@/store/workflow";

// xyflow 整个子树经这里进首屏 chunk；图只在面板/审批打开时才需要。
const WorkflowGraph = lazy(() =>
  import("@/components/workflow/workflow-graph").then((module) => ({
    default: module.WorkflowGraph,
  })),
);

type BadgeVariant = "brand" | "success" | "destructive" | "warn" | "secondary";

const STATUS_LABEL: Record<string, MsgKey> = {
  pending: "wfr.pending",
  running: "ag.running",
  completed: "ag.completed",
  errored: "wfr.errored",
  stopped: "wfr.stopped",
};

function statusVariant(status: WorkflowRunStatus | null | undefined): BadgeVariant {
  switch (status?.state) {
    case "running":
      return "brand";
    case "completed":
      return "success";
    case "errored":
      return "destructive";
    case "stopped":
      return "warn";
    default:
      return "secondary";
  }
}

function statusText(status: WorkflowRunStatus | null | undefined): string {
  if (!status) return "…";
  const key = STATUS_LABEL[status.state];
  const base = key ? t(key) : status.state;
  if (status.state === "stopped" && "reason" in status && status.reason) {
    return `${base} · ${status.reason}`;
  }
  return base;
}

function roleDotTone(status: string): string {
  switch (status) {
    case "running":
      return "bg-brand";
    case "throttled":
    case "suspended":
      return "bg-warn animate-pulse";
    case "done":
    case "completed":
      return "bg-success";
    case "failed":
    case "errored":
      return "bg-destructive";
    default:
      return "bg-text-tertiary/60";
  }
}

function extractUsage(usage: unknown): {
  spentTokens: number;
  costUsd: number | null;
} {
  if (!usage || typeof usage !== "object") return { spentTokens: 0, costUsd: null };
  const rec = usage as Record<string, unknown>;
  const spentTokens = typeof rec.spent_tokens === "number" ? rec.spent_tokens : 0;
  const costUsd = typeof rec.cost_usd === "number" && rec.cost_usd > 0 ? rec.cost_usd : null;
  return { spentTokens, costUsd };
}

function formatCost(usd: number): string {
  if (usd < 0.001) return `$${usd.toFixed(4)}`;
  if (usd < 0.1) return `$${usd.toFixed(3)}`;
  return `$${usd.toFixed(2)}`;
}

function formatResult(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

/** Workflow 运行列表标签：列出当前会话所有 run，点击某行打开独立的 workflow:<id> 标签。 */
export function WorkflowRunsPanel({ sessionId }: { sessionId: string }) {
  const translate = useT();
  const isDraft = sessionId === "draft-session";
  const readOnly = useTranscript((s) => s.bySession[sessionId]?.readOnly ?? true);
  const runList = useWorkflow((s) => selectSessionWorkflow(s, sessionId).runList);
  const approvalsCount = useWorkflow((s) => selectSessionWorkflow(s, sessionId).approvals.length);
  const [loading, setLoading] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);

  const reload = useCallback(() => {
    if (isDraft) return;
    setLoading(true);
    void workflowRuns(sessionId)
      .then((runs) => setWorkflowRunList(sessionId, runs))
      .catch((error) => toast.error(translate("slash.runs_failed", { error: String(error) })))
      .finally(() => setLoading(false));
  }, [isDraft, sessionId, translate]);

  useEffect(() => {
    reload();
  }, [reload]);

  const sortedRuns = useMemo(
    () => [...runList].sort((a, b) => (b.created_at_ms ?? 0) - (a.created_at_ms ?? 0)),
    [runList],
  );

  const quickAct = (
    event: React.MouseEvent,
    runId: string,
    fn: () => Promise<void>,
    label: string,
  ) => {
    event.stopPropagation();
    setBusyId(runId);
    void fn()
      .catch((error) =>
        toast.error(
          translate("wfr.act_failed", {
            label,
            error: error instanceof Error ? error.message : String(error),
          }),
        ),
      )
      .finally(() => setBusyId(null));
  };

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-4">
        <span className="text-ui font-medium text-foreground">{translate("wfr.runs_title")}</span>
        {!isDraft && (
          <IconButton label={translate("it.refresh")} size="xs" onClick={reload} disabled={loading}>
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
        )}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto p-3">
        {approvalsCount > 0 && (
          <button
            type="button"
            onClick={() => setWorkflowApprovalOpen(sessionId, true)}
            className="mb-3 flex w-full items-center justify-between gap-2 rounded-xl bg-warn/10 px-3 py-2 text-left text-xs text-foreground ring-1 ring-inset ring-warn/25 transition-colors hover:bg-warn/15"
          >
            <span className="flex items-center gap-2 font-medium">
              <AlertTriangleIcon className="size-3.5 shrink-0 text-warn" />
              <span>{translate("wfr.pending_approvals", { count: approvalsCount })}</span>
            </span>
            <Badge variant="warn">{translate("wfr.open")}</Badge>
          </button>
        )}

        {sortedRuns.length === 0 ? (
          <PanelEmpty title={translate("wfr.no_runs")} hint={translate("wfr.no_runs_hint")} />
        ) : (
          <div className="flex flex-col gap-1.5">
            {sortedRuns.map((run) => {
              const isRunning = run.status.state === "running" || run.status.state === "pending";
              const isStopped = run.status.state === "stopped";
              const durationMs =
                run.created_at_ms && run.finished_at_ms
                  ? Math.max(0, run.finished_at_ms - run.created_at_ms)
                  : null;
              return (
                <div
                  key={run.run_id}
                  className="group relative flex items-center gap-2 rounded-xl bg-card px-3 py-2.5 ring-1 ring-inset ring-border-subtle transition-colors hover:bg-surface-hover"
                >
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 flex-col gap-1 text-left"
                    onClick={() => openWorkflowRunTab(sessionId, run.run_id, true)}
                    onDoubleClick={() => openWorkflowRunTab(sessionId, run.run_id, false)}
                  >
                    <div className="flex items-center gap-2">
                      <Badge variant={statusVariant(run.status)}>
                        {run.status.state === "running" && (
                          <Loader2Icon className="size-3 motion-safe:animate-spin" />
                        )}
                        {statusText(run.status)}
                      </Badge>
                      <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
                        {run.title || run.run_id}
                      </span>
                    </div>
                    <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-2xs text-text-tertiary tabular-nums">
                      <span className="font-mono">{run.run_id}</span>
                      {run.created_at_ms && <span>{relativeTime(run.created_at_ms)}</span>}
                      {durationMs !== null && <span>{formatDuration(durationMs)}</span>}
                      {run.resumed_from && (
                        <span>{translate("wfr.resumed_from", { runId: run.resumed_from })}</span>
                      )}
                    </div>
                    {run.error && <p className="truncate text-xs text-destructive">{run.error}</p>}
                  </button>

                  {!readOnly && isRunning && (
                    <IconButton
                      label={translate("wfr.stop")}
                      size="xs"
                      disabled={busyId === run.run_id}
                      className="shrink-0 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
                      onClick={(e) =>
                        quickAct(
                          e,
                          run.run_id,
                          () => workflowStop(sessionId, run.run_id),
                          translate("wfr.stop"),
                        )
                      }
                    >
                      <SquareIcon className="text-destructive" />
                    </IconButton>
                  )}
                  {!readOnly && isStopped && (
                    <IconButton
                      label={translate("wfr.resume")}
                      size="xs"
                      disabled={busyId === run.run_id}
                      className="shrink-0 opacity-0 transition-opacity group-hover:opacity-100 focus-visible:opacity-100"
                      onClick={(e) =>
                        quickAct(
                          e,
                          run.run_id,
                          () => workflowResume(sessionId, run.run_id),
                          translate("wfr.resume"),
                        )
                      }
                    >
                      <PlayIcon className="text-success" />
                    </IconButton>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}

type RunTab = "overview" | "artifacts" | "log";

function TabPill({
  active,
  count,
  onClick,
  children,
}: {
  active: boolean;
  count?: number;
  onClick: () => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={cn(
        "inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium transition-colors",
        active
          ? "bg-accent text-foreground"
          : "text-muted-foreground hover:bg-surface-hover hover:text-foreground",
      )}
    >
      <span>{children}</span>
      {count !== undefined && count > 0 && (
        <span className="text-2xs text-text-tertiary tabular-nums">{count}</span>
      )}
    </button>
  );
}

/** 单个 Workflow 运行详情标签：Overview（图+指标+角色）/ Artifacts / Log 三段式视图。 */
export function WorkflowRunTabView({ sessionId, runId }: { sessionId: string; runId: string }) {
  const translate = useT();
  const isDraft = sessionId === "draft-session";
  const readOnly = useTranscript((s) => s.bySession[sessionId]?.readOnly ?? true);
  const view = useWorkflow((s) => selectSessionWorkflow(s, sessionId).runs[runId]);
  const [tab, setTab] = useState<RunTab>("overview");
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(!view);
  const [error, setError] = useState<string | null>(null);
  const statusState = view?.status?.state ?? null;
  const stoppable = statusState === "running" || statusState === "pending";
  const resumable = statusState === "stopped";

  const loadSnapshot = useCallback(() => {
    if (isDraft) return;
    setLoading(true);
    setError(null);
    void openWorkflowRun(sessionId, runId)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => setLoading(false));
  }, [isDraft, sessionId, runId]);

  useEffect(() => {
    if (isDraft) return;
    const current = selectSessionWorkflow(useWorkflow.getState(), sessionId).runs[runId];
    if (!current?.plan) loadSnapshot();
    else setLoading(false);
  }, [isDraft, sessionId, runId, loadSnapshot]);

  // 活跃期间轻量轮询补齐快照；切到终态时补拉一次拿 result / error / finished_at_ms。
  const prevState = useRef<string | null>(statusState);
  useEffect(() => {
    const previous = prevState.current;
    prevState.current = statusState;
    if (isDraft) return;
    const becameTerminal =
      (previous === "running" || previous === "pending") &&
      statusState !== null &&
      statusState !== "running" &&
      statusState !== "pending";
    if (!becameTerminal) return;
    const controller = new AbortController();
    void refreshWorkflowRun(sessionId, runId, controller.signal).catch(() => {});
    return () => controller.abort();
  }, [isDraft, sessionId, runId, statusState]);

  useEffect(() => {
    if (isDraft || !stoppable) return;
    const controller = new AbortController();
    let timer: number;
    const refresh = async () => {
      try {
        await refreshWorkflowRun(sessionId, runId, controller.signal);
      } catch {
        // 临时断线后重试，关闭标签时停止。
      }
      if (!controller.signal.aborted) timer = window.setTimeout(refresh, 1500);
    };
    timer = window.setTimeout(refresh, 1500);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [isDraft, sessionId, runId, stoppable]);

  const act = (fn: () => Promise<void>, label: string) => {
    setBusy(true);
    void fn()
      .catch((err) =>
        toast.error(
          translate("wfr.act_failed", {
            label,
            error: err instanceof Error ? err.message : String(err),
          }),
        ),
      )
      .finally(() => setBusy(false));
  };

  // 将运行时角色与静态 plan.roles 合并，避免首 ask 派发前 Roles 区空白。
  const mergedRoles = useMemo((): WorkflowRoleState[] => {
    if (!view) return [];
    const runtimeById = new Map(view.roles.map((r) => [r.role_id, r]));
    const planRoles = ((view.plan as WorkflowPlan | null)?.roles ?? []) as WorkflowPlanRole[];
    const list: WorkflowRoleState[] = [];
    const seen = new Set<string>();
    for (const pr of planRoles) {
      const id = pr.role_id ?? "";
      if (!id) continue;
      seen.add(id);
      const live = runtimeById.get(id);
      if (live) {
        list.push(live);
      } else {
        list.push({
          role_id: id,
          name: pr.name_pattern ?? id,
          fan_out: Boolean(pr.fan_out),
          status: "idle",
          model: pr.model_source?.kind === "literal" ? pr.model_source.model : undefined,
          asks_in_flight: 0,
          asks_done: 0,
          spent_tokens: 0,
        });
      }
    }
    for (const live of view.roles) {
      if (!seen.has(live.role_id)) list.push(live);
    }
    return list;
  }, [view]);

  // 同一 artifact_id 多次声明=版本序列；primary 置顶展示。
  const artifactGroups = useMemo(() => {
    if (!view) return [];
    const groups = new Map<string, Record<string, unknown>[]>();
    for (const artifact of view.artifacts) {
      const id = String(artifact.artifact_id ?? "");
      const list = groups.get(id) ?? [];
      list.push(artifact);
      groups.set(id, list);
    }
    return [...groups.entries()].sort(([, a], [, b]) => {
      const aPrimary = a.some((item) => Boolean(item.primary)) ? 1 : 0;
      const bPrimary = b.some((item) => Boolean(item.primary)) ? 1 : 0;
      return bPrimary - aPrimary;
    });
  }, [view]);

  const unassignedReports = useMemo(
    () => (view ? view.reports.filter((r) => !r.artifact_id) : []),
    [view],
  );

  const statusOfPhase = useCallback(
    (id: string) => {
      if (!view) return { status: "pending" };
      const openHole = view.holes.find((h) => h.site_id === id || h.name === id);
      if (openHole) return { status: "open" };
      const phase = view.phases.find((p) => p.id === id || p.name === id);
      if (!phase) return { status: "pending" };
      const parts: string[] = [];
      if ((phase.asks_done ?? 0) > 0) parts.push(`${phase.asks_done} ask`);
      if ((phase.world_done ?? 0) > 0) parts.push(`${phase.world_done} cmd`);
      return { status: phase.status, detail: parts.join(" · ") };
    },
    [view],
  );

  if (error && !view) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
        <p className="max-w-72 text-xs text-destructive">{error}</p>
        <Button size="xs" variant="secondary" onClick={loadSnapshot}>
          {translate("common.retry")}
        </Button>
      </div>
    );
  }

  if (!view) {
    return <PanelEmpty title={translate("common.loading")} />;
  }

  const plan = view.plan as WorkflowPlan | null;
  const usage = extractUsage(view.usage);
  const durationMs =
    view.created_at_ms && view.finished_at_ms
      ? Math.max(0, view.finished_at_ms - view.created_at_ms)
      : null;
  const totalPhases = plan?.phases?.length ?? view.phases.length;
  const donePhases = view.phases.filter(
    (p) => p.status === "done" || p.status === "completed",
  ).length;
  const roleModelEditable = !readOnly && !busy && (stoppable || resumable);
  const logEntriesCount = view.log.length + unassignedReports.length;
  const resultText =
    view.result !== undefined && view.result !== null ? formatResult(view.result) : null;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-10 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-4">
        <div className="flex min-w-0 items-center gap-1">
          <TabPill active={tab === "overview"} onClick={() => setTab("overview")}>
            Overview
          </TabPill>
          <TabPill
            active={tab === "artifacts"}
            count={artifactGroups.length}
            onClick={() => setTab("artifacts")}
          >
            {translate("wfr.artifacts")}
          </TabPill>
          <TabPill active={tab === "log"} count={logEntriesCount} onClick={() => setTab("log")}>
            {translate("wfr.log")}
          </TabPill>
        </div>

        <div className="flex shrink-0 items-center gap-1.5">
          <Badge variant={statusVariant(view.status)}>
            {statusState === "running" && (
              <Loader2Icon className="size-3 motion-safe:animate-spin" />
            )}
            {statusText(view.status)}
          </Badge>
          {resumable && (
            <Button
              variant="success"
              size="xs"
              disabled={readOnly || busy}
              onClick={() =>
                act(() => workflowResume(sessionId, view.run_id), translate("wfr.resume"))
              }
            >
              {translate("wfr.resume")}
            </Button>
          )}
          {stoppable && (
            <Button
              variant="destructive"
              size="xs"
              disabled={readOnly || busy}
              onClick={() => act(() => workflowStop(sessionId, view.run_id), translate("wfr.stop"))}
            >
              {translate("wfr.stop")}
            </Button>
          )}
          <IconButton
            label={translate("it.refresh")}
            size="xs"
            disabled={loading}
            onClick={loadSnapshot}
          >
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
        </div>
      </div>

      {tab === "overview" && (
        <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          <section className="space-y-2.5 rounded-xl bg-code/60 px-3.5 py-3 ring-1 ring-inset ring-border-subtle">
            <div className="flex flex-wrap items-start justify-between gap-2">
              <div className="min-w-0 flex-1">
                <h3 className="truncate text-ui font-medium text-foreground">{view.title}</h3>
                <div className="mt-0.5 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-2xs text-text-tertiary tabular-nums">
                  <span className="font-mono">{view.run_id}</span>
                  {view.created_at_ms && (
                    <span className="inline-flex items-center gap-1">
                      <ClockIcon className="size-3" />
                      {relativeTime(view.created_at_ms)}
                    </span>
                  )}
                  {view.resumed_from && (
                    <button
                      type="button"
                      onClick={() =>
                        openWorkflowRunTab(sessionId, view.resumed_from as string, false)
                      }
                      className="inline-flex items-center gap-1 text-brand hover:underline"
                    >
                      <GitBranchIcon className="size-3" />
                      <span>{translate("wfr.resumed_from", { runId: view.resumed_from })}</span>
                    </button>
                  )}
                </div>
              </div>
              {view.script_path && (
                <div className="flex shrink-0 items-center gap-1 rounded-md bg-card px-2 py-0.5 text-2xs text-muted-foreground ring-1 ring-inset ring-border-subtle">
                  <FileCode2Icon className="size-3 shrink-0" />
                  <span className="max-w-[160px] truncate font-mono" title={view.script_path}>
                    script.ts
                  </span>
                  <CopySnippetButton text={view.script_path} label={translate("wfr.open_script")} />
                </div>
              )}
            </div>

            {(usage.spentTokens > 0 ||
              usage.costUsd !== null ||
              durationMs !== null ||
              totalPhases > 0) && (
              <div className="flex flex-wrap gap-x-5 gap-y-1.5 border-t border-border-subtle pt-2.5 text-xs tabular-nums">
                {totalPhases > 0 && (
                  <div>
                    <span className="text-text-tertiary">Phases </span>
                    <span className="font-medium text-foreground">
                      {donePhases}/{totalPhases}
                    </span>
                  </div>
                )}
                {usage.spentTokens > 0 && (
                  <div>
                    <span className="text-text-tertiary">Tokens </span>
                    <span className="font-medium text-foreground">
                      {formatTokens(usage.spentTokens)}
                    </span>
                  </div>
                )}
                {usage.costUsd !== null && (
                  <div>
                    <span className="text-text-tertiary">Cost </span>
                    <span className="font-medium text-foreground">{formatCost(usage.costUsd)}</span>
                  </div>
                )}
                {durationMs !== null && (
                  <div>
                    <span className="text-text-tertiary">Duration </span>
                    <span className="font-medium text-foreground">
                      {formatDuration(durationMs)}
                    </span>
                  </div>
                )}
              </div>
            )}
          </section>

          {view.error && (
            <section className="flex items-start gap-2.5 rounded-xl bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive">
              <AlertCircleIcon className="mt-0.5 size-4 shrink-0" />
              <p className="min-w-0 flex-1 break-words whitespace-pre-wrap leading-5">
                {view.error}
              </p>
            </section>
          )}

          {view.holes.length > 0 && (
            <section className="space-y-2 rounded-xl bg-warn/10 px-3.5 py-3 ring-1 ring-inset ring-warn/25">
              <div className="flex items-center gap-2 text-xs font-medium text-foreground">
                <CircleHelpIcon className="size-3.5 shrink-0 text-warn" />
                <span>{translate("wfr.holes")}</span>
                <span className="text-2xs font-normal text-muted-foreground">
                  {translate("wfr.hole_waiting")}
                </span>
              </div>
              <div className="space-y-1.5">
                {view.holes.map((hole) => (
                  <div
                    key={String(hole.name)}
                    className="rounded-lg bg-card px-3 py-2 text-xs ring-1 ring-inset ring-border-subtle"
                  >
                    <div className="font-mono font-medium text-foreground">{String(hole.name)}</div>
                    {typeof hole.prompt === "string" && hole.prompt && (
                      <p className="mt-0.5 text-muted-foreground">{hole.prompt}</p>
                    )}
                  </div>
                ))}
              </div>
            </section>
          )}

          {resultText !== null && (
            <section className="space-y-1.5 rounded-xl bg-code/70 px-3.5 py-3 ring-1 ring-inset ring-border-subtle">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs font-medium text-muted-foreground">Result</span>
                <CopySnippetButton text={resultText} />
              </div>
              <pre className="max-h-60 overflow-auto font-mono text-xs whitespace-pre-wrap break-words text-foreground">
                {resultText}
              </pre>
            </section>
          )}

          {(plan?.phases?.length ?? 0) > 0 && (
            <div className="h-[280px] shrink-0">
              <Suspense
                fallback={
                  <div className="grid h-full place-items-center rounded-xl bg-widget-stage text-ui text-muted-foreground ring-1 ring-inset ring-border-subtle">
                    …
                  </div>
                }
              >
                <WorkflowGraph plan={plan} statusOf={statusOfPhase} />
              </Suspense>
            </div>
          )}

          {mergedRoles.length > 0 && (
            <section className="space-y-1.5">
              <div className="text-xs font-medium text-muted-foreground">
                {translate("wfr.roles")}
              </div>
              <div className="divide-y divide-border-subtle rounded-xl bg-code/60 ring-1 ring-inset ring-border-subtle">
                {mergedRoles.map((role) => {
                  const totalAsks = (role.asks_in_flight ?? 0) + (role.asks_done ?? 0);
                  return (
                    <div
                      key={role.role_id}
                      className="flex flex-wrap items-center justify-between gap-3 px-3 py-2.5"
                    >
                      <div className="min-w-0 flex-1 space-y-0.5">
                        <div className="flex items-center gap-2 text-ui font-medium text-foreground">
                          <span
                            className={cn("size-2 shrink-0 rounded-full", roleDotTone(role.status))}
                          />
                          <span className="truncate">{role.name ?? role.role_id}</span>
                          {role.fan_out && <Badge variant="secondary">×N</Badge>}
                        </div>
                        <div className="flex flex-wrap items-center gap-x-2.5 text-2xs text-text-tertiary tabular-nums">
                          <span>{role.status}</span>
                          {totalAsks > 0 && (
                            <span>
                              {role.asks_done ?? 0}/{totalAsks} asks
                            </span>
                          )}
                          {(role.spent_tokens ?? 0) > 0 && (
                            <span>{formatTokens(role.spent_tokens ?? 0)} tok</span>
                          )}
                        </div>
                      </div>
                      <div className="w-[216px] shrink-0">
                        <WorkflowModelSelect
                          value={role.model ?? ""}
                          disabled={!roleModelEditable}
                          ariaLabel={role.name ?? role.role_id}
                          onSelect={(selector) => {
                            act(
                              () =>
                                workflowSetRoleModel(
                                  sessionId,
                                  view.run_id,
                                  role.role_id,
                                  selector || "inherit",
                                ),
                              translate("wfr.hot_swap"),
                            );
                          }}
                        />
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {view.commands.length > 0 && (
            <section className="space-y-1.5">
              <div className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <TerminalIcon className="size-3.5" />
                <span>{translate("wfa.commands")}</span>
              </div>
              <div className="flex flex-wrap gap-1.5">
                {view.commands.map((command) => (
                  <code
                    key={command}
                    className="rounded-md bg-code px-2 py-0.5 font-mono text-xs text-foreground ring-1 ring-inset ring-border-subtle"
                  >
                    {command}
                  </code>
                ))}
              </div>
            </section>
          )}
        </div>
      )}

      {tab === "artifacts" && (
        <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4">
          {artifactGroups.length === 0 ? (
            <PanelEmpty title={translate("wfr.no_artifacts")} />
          ) : (
            artifactGroups.map(([id, versions]) => (
              <ArtifactCard
                key={id}
                run={view}
                artifact={versions[versions.length - 1]}
                versions={versions}
                sessionId={sessionId}
              />
            ))
          )}
        </div>
      )}

      {tab === "log" && (
        <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          {logEntriesCount === 0 ? (
            <PanelEmpty title={translate("wfr.no_logs")} />
          ) : (
            <>
              {unassignedReports.length > 0 && (
                <section className="space-y-1.5">
                  <div className="text-xs font-medium text-muted-foreground">
                    {translate("wfr.reports")}
                  </div>
                  <div className="divide-y divide-border-subtle rounded-xl bg-code/70 ring-1 ring-inset ring-border-subtle">
                    {unassignedReports.slice(-50).map((report, index) => (
                      <pre
                        // biome-ignore lint/suspicious/noArrayIndexKey: report item 可重复，按到达顺序展示
                        key={`${index}:${JSON.stringify(report.item)}`}
                        className="overflow-x-auto px-3 py-2 font-mono text-xs whitespace-pre-wrap break-words text-foreground"
                      >
                        {formatResult(report.item)}
                      </pre>
                    ))}
                  </div>
                </section>
              )}

              {view.log.length > 0 && (
                <section className="space-y-1.5">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-medium text-muted-foreground">
                      {translate("wfr.log")}
                    </span>
                    <CopySnippetButton text={view.log.join("\n")} />
                  </div>
                  <pre className="overflow-auto rounded-xl bg-code p-3 font-mono text-xs whitespace-pre-wrap leading-5 text-muted-foreground ring-1 ring-inset ring-border-subtle">
                    {view.log.join("\n")}
                  </pre>
                </section>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
