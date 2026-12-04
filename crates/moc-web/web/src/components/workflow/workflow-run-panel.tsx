// workflow 面板标签视图：WorkflowRunsPanel（运行列表）+ WorkflowRunTabView（单 run 实时详情）。
// 实时图着色 + role 模型热改 + reports/artifacts/log/holes + 停止/续跑。
// artifacts 按 member 渲染：file/markdown 预览（session/workflow_artifact 取内容），
// table key 去重、metrics 取最新值、board 按 status 分列（无专用组件，Tailwind 注释处自绘），
// chart 经 Streamdown/Mermaid 渲染。

import { Loader2Icon, RefreshCwIcon } from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useState } from "react";
import { toast } from "sonner";
import { Streamdown } from "streamdown";
import {
  streamdownControls,
  streamdownPlugins,
  useStreamdownTranslations,
} from "@/components/ai-elements/message";
import { IconButton } from "@/components/common/icon-button";
import { PanelEmpty } from "@/components/panels/inspector-tabs";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { WorkflowModelSelect } from "@/components/workflow/workflow-model-select";
import { type MsgKey, t, useT } from "@/lib/i18n";
import { type ChartSpecLite, chartToMermaid } from "@/lib/workflow-chart";
import type { WorkflowRunStatus } from "@/protocol/types";
import { openWorkflowRunTab } from "@/store/panel-actions";
import { useTranscript } from "@/store/transcript";
import type { WorkflowRunView } from "@/store/workflow";
import {
  openWorkflowRun,
  refreshWorkflowRun,
  selectSessionWorkflow,
  setWorkflowRunList,
  useWorkflow,
  workflowArtifact,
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

const STATUS_LABEL: Record<string, MsgKey> = {
  pending: "wfr.pending",
  running: "ag.running",
  completed: "ag.completed",
  errored: "wfr.errored",
  stopped: "wfr.stopped",
};

function statusText(status: WorkflowRunStatus | null): string {
  if (!status) return "…";
  const key = STATUS_LABEL[status.state];
  return key ? t(key) : status.state;
}

/** report item 的 dot path 取值（"a.b" → item.a.b）。 */
function fieldGet(item: unknown, field: string): unknown {
  let cur = item;
  for (const part of field.split(".")) {
    if (cur == null || typeof cur !== "object") return undefined;
    cur = (cur as Record<string, unknown>)[part];
  }
  return cur;
}

function fieldText(item: unknown, field: string): string {
  const v = fieldGet(item, field);
  return v == null ? "—" : typeof v === "string" ? v : JSON.stringify(v);
}

function ArtifactBlock({
  run,
  artifact,
  versions,
  sessionId,
}: {
  run: WorkflowRunView;
  artifact: Record<string, unknown>;
  /** 同一 artifact_id 的全部声明（=版本序列，索引 0 为 v1）。 */
  versions: Record<string, unknown>[];
  sessionId: string;
}) {
  const translations = useStreamdownTranslations();
  const member = String(artifact.member ?? "file");
  const id = String(artifact.artifact_id ?? "");
  const spec = (artifact.spec ?? {}) as Record<string, unknown>;
  const items = run.reports.filter((r) => r.artifact_id === id).map((r) => r.item);
  const [content, setContent] = useState<string | null>(null);
  // 版本从 1 起；默认最新（最后一版）。
  const [version, setVersion] = useState(versions.length);

  const load = (v: number) => {
    void workflowArtifact({
      session_id: sessionId,
      run_id: run.run_id,
      artifact_id: id,
      version: v,
    })
      .then((result) =>
        setContent(
          typeof result.content === "string"
            ? result.content
            : JSON.stringify(result.content, null, 2),
        ),
      )
      .catch((error) => toast.error(t("wfr.artifact_failed", { error: String(error) })));
  };

  return (
    <div className="space-y-1">
      <div className="text-ui text-foreground">
        [{member}] {String(spec.title ?? artifact.title ?? id)}
      </div>
      {versions.length > 1 && (
        <Select
          value={String(version)}
          onValueChange={(v) => {
            setVersion(Number(v));
            setContent(null);
          }}
        >
          <SelectTrigger className="h-7 w-[110px] text-ui">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {Array.from({ length: versions.length }, (_, i) => i + 1).map((v) => (
              <SelectItem key={v} value={String(v)}>
                v{v}/{versions.length}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      )}
      {member === "file" || member === "markdown" ? (
        content === null ? (
          <Button
            variant="ghost"
            size="sm"
            onClick={() => load(version)}
            className="h-7 px-2 text-ui"
          >
            {t("wfr.view")}
          </Button>
        ) : member === "markdown" ? (
          <Streamdown
            plugins={streamdownPlugins}
            controls={streamdownControls}
            translations={translations}
          >
            {content}
          </Streamdown>
        ) : (
          <pre className="max-h-64 overflow-auto whitespace-pre-wrap text-ui">{content}</pre>
        )
      ) : null}
      {member === "table" && <TableArtifact spec={spec} items={items} />}
      {member === "metrics" && <MetricsArtifact spec={spec} items={items} />}
      {member === "board" && <BoardArtifact spec={spec} items={items} />}
      {member === "chart" && <ChartArtifact spec={spec} items={items} />}
    </div>
  );
}

type Field = { field?: string; label?: string; unit?: string };

function fieldLabel(f: Field): string {
  return `${f.label ?? f.field ?? "?"}${f.unit ? ` ${f.unit}` : ""}`;
}

function TableArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const columns = (spec.columns ?? []) as Field[];
  const key = spec.key as string | undefined;
  // key 去重：同 key 后续项替换（保序取最后值）。
  const rows = useMemo(() => {
    const map = new Map<string, unknown>();
    for (const item of items) {
      map.set(key ? fieldText(item, key) : String(map.size), item);
    }
    return [...map.values()];
  }, [items, key]);
  // 无表格组件，用最小 Tailwind 网格外貌渲染（AI Elements 未提供表格）。
  return (
    <div className="text-ui">
      <div className="flex gap-4 text-muted-foreground">
        {columns.map((c) => (
          <span key={fieldLabel(c)}>{fieldLabel(c)}</span>
        ))}
      </div>
      {rows.map((row, i) => (
        <div key={fieldText(row, (spec.key as string) ?? "id") + String(i)} className="flex gap-4">
          {columns.map((c) => (
            <span key={fieldLabel(c)}>{fieldText(row, c.field ?? "")}</span>
          ))}
        </div>
      ))}
    </div>
  );
}

function MetricsArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const fields = (spec.metrics ?? []) as Field[];
  return (
    <div className="flex flex-wrap gap-3 text-ui">
      {fields.map((f) => {
        const path = f.field ?? "";
        const latest = [...items].reverse().find((item) => fieldGet(item, path) !== undefined);
        const value = latest === undefined ? "—" : fieldText(latest, path);
        return (
          <div key={fieldLabel(f)} className="rounded-lg bg-muted px-3 py-1.5">
            <span className="text-muted-foreground">{fieldLabel(f)}</span> {value}
          </div>
        );
      })}
    </div>
  );
}

function BoardArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const keyF = String(spec.key ?? "");
  const statusF = String(spec.status ?? "");
  const columns = [...((spec.columns ?? []) as string[]), "other"];
  // key 去重：后到同 key 卡移动/更新。
  const cards = useMemo(() => {
    const map = new Map<string, unknown>();
    for (const item of items) map.set(fieldText(item, keyF), item);
    return [...map.entries()];
  }, [items, keyF]);
  const titleF = String(spec.card_title ?? spec.cardTitle ?? keyF);
  return (
    <div className="flex gap-4 text-ui">
      {columns.map((column) => {
        const inColumn = cards.filter(([, item]) =>
          column === "other"
            ? !columns.slice(0, -1).includes(fieldText(item, statusF))
            : fieldText(item, statusF) === column,
        );
        return (
          <div key={column} className="min-w-0 flex-1">
            <div className="text-muted-foreground">
              {column} ×{inColumn.length}
            </div>
            {inColumn.map(([key, item]) => (
              <div key={key} className="truncate">
                {fieldText(item, titleF)}
              </div>
            ))}
          </div>
        );
      })}
    </div>
  );
}

function ChartArtifact({ spec, items }: { spec: Record<string, unknown>; items: unknown[] }) {
  const t = useT();
  const translations = useStreamdownTranslations();
  // 经现有 Streamdown/Mermaid 管线渲染（xychart-beta / quadrantChart）。
  const source = chartToMermaid(spec as ChartSpecLite, items);
  if (!source) return <div className="text-ui text-text-tertiary">{t("wfr.no_data")}</div>;
  return (
    <Streamdown
      plugins={streamdownPlugins}
      controls={streamdownControls}
      translations={translations}
    >
      {`\`\`\`mermaid
${source}
\`\`\``}
    </Streamdown>
  );
}

/** Workflow 运行列表标签：列出当前会话所有 run，点击某行打开独立的 workflow:<id> 标签。 */
export function WorkflowRunsPanel({ sessionId }: { sessionId: string }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const runList = useWorkflow((s) => selectSessionWorkflow(s, sessionId).runList);
  const [loading, setLoading] = useState(false);

  const reload = () => {
    if (isDraft) return;
    setLoading(true);
    void workflowRuns(sessionId)
      .then((runs) => setWorkflowRunList(sessionId, runs))
      .catch((error) => toast.error(t("slash.runs_failed", { error: String(error) })))
      .finally(() => setLoading(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: 挂载与切会话时拉取运行列表
  useEffect(() => {
    reload();
  }, [isDraft, sessionId]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-8 shrink-0 items-center justify-between gap-2 border-b border-border-subtle px-3">
        <span className="text-xs font-medium text-muted-foreground">{t("wfr.runs_title")}</span>
        {!isDraft && (
          <IconButton label={t("it.refresh")} size="xs" onClick={reload} disabled={loading}>
            {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
          </IconButton>
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {runList.length === 0 ? (
          <PanelEmpty title={t("wfr.no_runs")} />
        ) : (
          <div className="flex flex-col gap-1">
            {runList.map((run) => (
              <button
                key={run.run_id}
                type="button"
                className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-ui transition-colors hover:bg-surface-hover"
                onClick={() => openWorkflowRunTab(sessionId, run.run_id, true)}
                onDoubleClick={() => openWorkflowRunTab(sessionId, run.run_id, false)}
              >
                <Badge variant="secondary">{statusText(run.status)}</Badge>
                <span className="min-w-0 flex-1 truncate text-foreground">
                  {run.title ?? run.run_id}
                </span>
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

/** 单个 Workflow 运行详情标签：图 + role 模型热改 + reports / artifacts / holes / log。 */
export function WorkflowRunTabView({ sessionId, runId }: { sessionId: string; runId: string }) {
  const t = useT();
  const isDraft = sessionId === "draft-session";
  const readOnly = useTranscript((s) => s.bySession[sessionId]?.readOnly ?? true);
  const view = useWorkflow((s) => selectSessionWorkflow(s, sessionId).runs[runId]);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(!view);
  const [error, setError] = useState<string | null>(null);
  const stoppable = view?.status?.state === "running" || view?.status?.state === "pending";

  const loadSnapshot = () => {
    if (isDraft) return;
    setLoading(true);
    setError(null);
    void openWorkflowRun(sessionId, runId)
      .catch((err) => setError(err instanceof Error ? err.message : String(err)))
      .finally(() => setLoading(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: 恢复持久化标签或打开新 run 时拉快照
  useEffect(() => {
    if (isDraft) return;
    if (!selectSessionWorkflow(useWorkflow.getState(), sessionId).runs[runId]) loadSnapshot();
    else setLoading(false);
  }, [isDraft, sessionId, runId]);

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
          t("wfr.act_failed", { label, error: err instanceof Error ? err.message : String(err) }),
        ),
      )
      .finally(() => setBusy(false));
  };

  if (error && !view) {
    return (
      <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
        <p className="max-w-72 text-xs text-destructive">{error}</p>
        <Button size="xs" variant="secondary" onClick={loadSnapshot}>
          {t("common.retry")}
        </Button>
      </div>
    );
  }

  if (!view) {
    return <PanelEmpty title={t("common.loading")} />;
  }

  const resumable = view.status?.state === "stopped";

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-2 border-b border-border-subtle px-3">
        <span className="min-w-0 flex-1 truncate text-ui font-medium text-foreground">
          {view.title}
        </span>
        <Badge variant="secondary">{statusText(view.status)}</Badge>
        {resumable && (
          <Button
            variant="success"
            size="xs"
            disabled={readOnly || busy}
            onClick={() => act(() => workflowResume(sessionId, view.run_id), t("wfr.resume"))}
          >
            {t("wfr.resume")}
          </Button>
        )}
        {stoppable && (
          <Button
            variant="destructive"
            size="xs"
            disabled={readOnly || busy}
            onClick={() => act(() => workflowStop(sessionId, view.run_id), t("wfr.stop"))}
          >
            {t("wfr.stop")}
          </Button>
        )}
        <IconButton label={t("it.refresh")} size="xs" disabled={loading} onClick={loadSnapshot}>
          {loading ? <Loader2Icon className="animate-spin" /> : <RefreshCwIcon />}
        </IconButton>
      </div>

      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-3">
        <div className="h-[280px] shrink-0">
          <Suspense
            fallback={
              <div className="grid h-full place-items-center text-ui text-muted-foreground">…</div>
            }
          >
            <WorkflowGraph
              plan={view.plan}
              statusOf={(id) => {
                const phase = view.phases.find((p) => p.id === id);
                return phase
                  ? {
                      status: phase.status,
                      detail: `ask ${phase.asks_done ?? 0} · world ${phase.world_done ?? 0}`,
                    }
                  : { status: "pending" };
              }}
            />
          </Suspense>
        </div>

        <div className="flex flex-col gap-2">
          <div className="text-xs font-medium text-muted-foreground">{t("wfr.roles")}</div>
          {view.roles.map((role) => (
            <Card
              key={role.role_id}
              className="flex-row flex-wrap items-center justify-between gap-x-3 gap-y-2 rounded-xl bg-code p-3 text-ui"
            >
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 font-medium">
                  <span className="truncate">{role.name ?? role.role_id}</span>
                  {role.fan_out && <Badge variant="secondary">×N</Badge>}
                </div>
                <div className="text-xs text-text-tertiary">
                  {role.status} {role.asks_done ?? 0}/
                  {(role.asks_in_flight ?? 0) + (role.asks_done ?? 0)} asks
                  {role.spent_tokens ? ` ${role.spent_tokens} tok` : ""}
                </div>
              </div>
              <WorkflowModelSelect
                value={role.model ?? ""}
                disabled={readOnly || busy}
                onSelect={(selector) => {
                  if (!selector) return;
                  act(
                    () => workflowSetRoleModel(sessionId, view.run_id, role.role_id, selector),
                    t("wfr.hot_swap"),
                  );
                }}
              />
            </Card>
          ))}
        </div>

        {view.reports.length > 0 && (
          <div className="flex flex-col gap-1">
            <div className="text-xs font-medium text-muted-foreground">{t("wfr.reports")}</div>
            {view.reports.slice(-20).map((report, index) => (
              <div
                // biome-ignore lint/suspicious/noArrayIndexKey: report item 可重复，按到达顺序展示
                key={`${index}:${JSON.stringify(report.item)}`}
                className="truncate text-ui text-text-tertiary"
              >
                {JSON.stringify(report.item)}
              </div>
            ))}
          </div>
        )}

        {view.artifacts.length > 0 && (
          <div className="flex flex-col gap-2">
            <div className="text-xs font-medium text-muted-foreground">{t("wfr.artifacts")}</div>
            {(() => {
              // 同一 artifact_id 多次声明=版本；展示取最新声明，版本序列全传给块。
              const groups = new Map<string, Record<string, unknown>[]>();
              for (const artifact of view.artifacts) {
                const id = String(artifact.artifact_id ?? "");
                const list = groups.get(id) ?? [];
                list.push(artifact);
                groups.set(id, list);
              }
              return [...groups.entries()].map(([id, versions]) => (
                <ArtifactBlock
                  key={id}
                  run={view}
                  artifact={versions[versions.length - 1]}
                  versions={versions}
                  sessionId={sessionId}
                />
              ));
            })()}
          </div>
        )}

        {view.holes.length > 0 && (
          <div className="flex flex-col gap-1">
            <div className="text-xs font-medium text-muted-foreground">{t("wfr.holes")}</div>
            {view.holes.map((hole) => (
              <div key={String(hole.name)} className="text-ui text-warn">
                ? {String(hole.name)} {typeof hole.prompt === "string" ? `— ${hole.prompt}` : ""}
              </div>
            ))}
          </div>
        )}

        {view.log.length > 0 && (
          <div className="flex flex-col gap-1">
            <div className="text-xs font-medium text-muted-foreground">{t("wfr.log")}</div>
            <pre className="max-h-48 overflow-auto rounded-lg bg-code p-2.5 font-mono text-xs whitespace-pre-wrap text-text-tertiary">
              {view.log.join("\n")}
            </pre>
          </div>
        )}
      </div>
    </div>
  );
}
